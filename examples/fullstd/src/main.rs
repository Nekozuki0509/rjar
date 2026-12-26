//! std の主要機能を一通り使い、結果を検証する。
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    os::unix::{fs::MetadataExt, net::UnixStream},
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, RwLock, atomic::*, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};

struct D<'a>(&'a AtomicU32);
impl Drop for D<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
thread_local!(static TL: std::cell::Cell<u32> = const { std::cell::Cell::new(1) });

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
struct P { name: String, v: Vec<f64>, big: u64 }

fn t(name: &str, f: impl FnOnce() + std::panic::UnwindSafe) -> bool {
    let ok = std::panic::catch_unwind(f).is_ok();
    println!("{} {name}", if ok { "ok  " } else { "FAIL" });
    ok
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("child") {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).unwrap();
        print!("child:{s}:{}", std::env::var("K").unwrap());
        std::process::exit(7);
    }
    if std::env::args().nth(1).as_deref() == Some("bench") {
        return bench();
    }
    let dir = std::env::temp_dir().join(format!("rjar-{}", std::process::id()));
    fs::create_dir_all(dir.join("a/b")).unwrap();
    let mut ok = true;
    ok &= t("thread / mpsc / Mutex / Condvar / RwLock / scope", || {
        let (tx, rx) = mpsc::channel();
        let hs: Vec<_> = (0..8u64).map(|i| { let tx = tx.clone(); thread::Builder::new().name(format!("w{i}")).spawn(move || {
            TL.with(|c| { assert_eq!(c.get(), 1); c.set(2) });
            assert_eq!(thread::current().name().unwrap(), format!("w{i}"));
            tx.send(i * i).unwrap() }).unwrap() }).collect();
        drop(tx);
        assert_eq!(rx.iter().sum::<u64>(), 140);
        hs.into_iter().for_each(|h| h.join().unwrap());
        let p = Arc::new((Mutex::new(false), Condvar::new()));
        let q = p.clone();
        thread::spawn(move || { thread::sleep(Duration::from_millis(20)); *q.0.lock().unwrap() = true; q.1.notify_all() });
        let g = p.1.wait_timeout_while(p.0.lock().unwrap(), Duration::from_secs(5), |b| !*b).unwrap();
        assert!(*g.0 && !g.1.timed_out());
        let n = RwLock::new(0);
        thread::scope(|s| for _ in 0..4 { s.spawn(|| for _ in 0..10000 { *n.write().unwrap() += 1 }); });
        assert_eq!(*n.read().unwrap(), 40000);
    });
    ok &= t("panic: catch_unwind / Drop / スレッド越しの join", || {
        std::panic::set_hook(Box::new(|_| {}));
        let c = AtomicU32::new(0);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { let _a = D(&c); let _b = D(&c); let v: Vec<i32> = vec![]; v[std::hint::black_box(3)] }));
        assert!(r.is_err() && c.load(Ordering::SeqCst) == 2);
        let e = thread::spawn(|| panic!("boom {}", std::hint::black_box(1))).join().unwrap_err();
        assert_eq!(e.downcast_ref::<String>().unwrap(), "boom 1");
        let _ = std::panic::take_hook();
    });
    let d = dir.clone();
    ok &= t("fs: 読み書き / metadata / read_dir / symlink / remove_dir_all", move || {
        let f = d.join("a/x.txt");
        fs::write(&f, "hello\nworld\n").unwrap();
        fs::OpenOptions::new().append(true).open(&f).unwrap().write_all(b"!\n").unwrap();
        let m = fs::metadata(&f).unwrap();
        assert!(m.len() == 14 && m.is_file() && m.nlink() == 1 && m.blksize() > 0);
        assert!(SystemTime::now().duration_since(m.modified().unwrap()).unwrap() < Duration::from_secs(60));
        assert_eq!(BufReader::new(fs::File::open(&f).unwrap()).lines().count(), 3);
        std::os::unix::fs::symlink(&f, d.join("a/l")).unwrap();
        assert!(fs::symlink_metadata(d.join("a/l")).unwrap().is_symlink());
        assert_eq!(fs::canonicalize(d.join("a/l")).unwrap(), fs::canonicalize(&f).unwrap());
        fs::copy(&f, d.join("a/y")).unwrap();
        assert_eq!(fs::read_dir(d.join("a")).unwrap().count(), 4);
        fs::remove_dir_all(&d).unwrap();
        assert!(!d.exists());
        assert_eq!(fs::read("/nonexistent").unwrap_err().kind(), std::io::ErrorKind::NotFound);
    });
    ok &= t("net: TCP / UDP / Unix ソケット / 名前解決", || {
        let l = TcpListener::bind("localhost:0").unwrap();
        let a = l.local_addr().unwrap();
        let h = thread::spawn(move || { let (mut s, _) = l.accept().unwrap(); let mut b = [0; 4]; s.read_exact(&mut b).unwrap(); s.write_all(&b).unwrap() });
        let mut s = TcpStream::connect(a).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(b"ping").unwrap();
        let mut b = String::new(); s.read_to_string(&mut b).unwrap(); h.join().unwrap();
        assert_eq!(b, "ping");
        let (x, y) = (UdpSocket::bind("127.0.0.1:0").unwrap(), UdpSocket::bind("127.0.0.1:0").unwrap());
        x.send_to(b"u", y.local_addr().unwrap()).unwrap();
        assert_eq!(y.recv_from(&mut [0; 9]).unwrap().0, 1);
        let (mut p, mut q) = UnixStream::pair().unwrap();
        p.write_all(b"z").unwrap(); q.read_exact(&mut [0; 1]).unwrap();
    });
    ok &= t("process: 自分自身を起動 / pipe / env / 終了コード", || {
        let mut c = Command::new(std::env::current_exe().unwrap()).arg("child").env("K", "V").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(b"in").unwrap();
        let o = c.wait_with_output().unwrap();
        assert_eq!((o.status.code(), &o.stdout[..]), (Some(7), &b"child:in:V"[..]));
        assert_eq!(Command::new("sh").args(["-c", "echo $((6*7))"]).output().unwrap().stdout, b"42\n");
    });
    ok &= t("HashMap / 時刻 / u128 / f64 / 文字列", || {
        let m: HashMap<_, _> = (0..1000).map(|i| (format!("k{i}"), i)).collect();
        assert_eq!(m["k999"], 999);
        let i = Instant::now(); thread::sleep(Duration::from_millis(5)); assert!(i.elapsed() >= Duration::from_millis(5));
        assert_eq!(std::hint::black_box(u128::MAX) / 1_000_000_007, 340282366920938463463374607431768211455u128 / 1_000_000_007);
        assert_eq!(format!("{:.6}", std::hint::black_box(2f64).sqrt().sin().powf(1.5)), "0.981705");
        assert_eq!("日本語".to_uppercase().chars().rev().collect::<String>(), "語本日");
    });
    ok &= t("crates: serde_json / regex / rayon / tokio", || {
        let p = P { name: "ラズパイ".into(), v: vec![1.5, -0.1, 1e300], big: u64::MAX };
        assert_eq!(serde_json::from_str::<P>(&serde_json::to_string(&p).unwrap()).unwrap(), p);
        let r = regex::Regex::new(r"(\w+)@(\w+)\.com").unwrap();
        assert_eq!(&r.captures("xx foo@bar.com").unwrap()[2], "bar");
        use rayon::prelude::*;
        assert_eq!((0..100000u64).into_par_iter().map(|x| x % 7).sum::<u64>(), 299995);
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let a = l.local_addr().unwrap();
            tokio::spawn(async move { loop { let (mut s, _) = l.accept().await.unwrap(); tokio::spawn(async move { let mut b = [0; 2]; s.read_exact(&mut b).await.unwrap(); s.write_all(&b).await.unwrap() }); } });
            let hs: Vec<_> = (0..50).map(|_| tokio::spawn(async move { let mut s = tokio::net::TcpStream::connect(a).await.unwrap(); s.write_all(b"ok").await.unwrap(); let mut b = String::new(); s.read_to_string(&mut b).await.unwrap(); assert_eq!(b, "ok") })).collect();
            for h in hs { h.await.unwrap() }
            let o = tokio::process::Command::new("echo").arg("t").output().await.unwrap();
            assert_eq!(o.stdout, b"t\n");
        });
    });
    println!("{}", if ok { "すべて成功" } else { "失敗あり" });
    std::process::exit(!ok as i32);
}

fn bench() {
    let time = |n: &str, f: &dyn Fn() -> u64| { let b = (0..5).map(|_| { let i = Instant::now(); std::hint::black_box(f()); i.elapsed() }).min().unwrap(); println!("{n}\t{:.1} ms", b.as_secs_f64() * 1e3) };
    time("sieve", &|| { let n = 20_000_000; let mut s = vec![true; n]; let mut i = 2; while i * i < n { if s[i] { let mut j = i * i; while j < n { s[j] = false; j += i } } i += 1 } s.iter().filter(|x| **x).count() as u64 });
    time("matmul_f32", &|| { let n = 384; let a = vec![1.5f32; n * n]; let b = vec![0.5f32; n * n]; let mut c = vec![0f32; n * n]; for i in 0..n { for k in 0..n { let x = a[i * n + k]; for (c, b) in c[i * n..][..n].iter_mut().zip(&b[k * n..][..n]) { *c += x * b } } } c[5] as u64 });
    time("hashmap", &|| { let mut m = HashMap::new(); for i in 0..1_000_000u64 { *m.entry(i.wrapping_mul(0x9E3779B97F4A7C15) >> 44).or_insert(0u64) += i } m.len() as u64 });
    time("regex", &|| { let s = "lorem ipsum foo@bar.com dolor sit amet ".repeat(50_000); regex::Regex::new(r"\w+@\w+\.com").unwrap().find_iter(&s).count() as u64 });
    time("json", &|| { let v: Vec<P> = (0..50_000).map(|i| P { name: format!("n{i}"), v: vec![i as f64 * 0.1; 4], big: i }).collect(); let s = serde_json::to_string(&v).unwrap(); serde_json::from_str::<Vec<P>>(&s).unwrap().len() as u64 });
}
