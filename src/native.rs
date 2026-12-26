//! 実行する端末側: 断片ごとに機械語へ変換してリンクし、結果をキャッシュする。
use crate::{
    FORMAT, Res, build, cache_dir,
    retarget::{self, Arch},
    runtime::{self, Libc},
    tools::{llvm, sh},
};
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// 仮想ターゲットには SIMD がないので、ベクトル化は CPU が決まってから行う。
const VECTORIZE: &str = "strip-dead-prototypes,function(loop-vectorize,slp-vectorizer,vector-combine,instcombine<no-verify-fixpoint>,loop-mssa(licm),simplifycfg)";

type Zip = zip::ZipArchive<fs::File>;

fn open(file: &Path) -> Res<Zip> {
    Ok(zip::ZipArchive::new(fs::File::open(file).map_err(|e| format!("{}: {e}", file.display()))?)?)
}

fn entry(z: &mut Zip, name: &str) -> Res<Vec<u8>> {
    let mut v = vec![];
    z.by_name(name)?.read_to_end(&mut v)?;
    Ok(v)
}

pub fn manifest(file: &Path) -> Res<serde_json::Value> {
    Ok(serde_json::from_slice(&entry(&mut open(file)?, "rjar.json")?)?)
}

pub struct Target {
    pub arch: Arch,
    pub opt: u8,
    /// 指定がなければ、dlopen を使うものとライブラリは glibc、それ以外は musl
    pub libc: Option<Libc>,
}

pub fn compile(file: &Path, t: &Target, out: &Path) -> Res<()> {
    let m = manifest(file)?;
    if m["format"] != FORMAT || m["llvm"] != retarget::LLVM_MAJOR {
        return Err("この rjar は別の形式または別の LLVM 版で作られています".into());
    }
    let tmp = std::env::temp_dir().join(format!("rjar-{}", std::process::id()));
    fs::create_dir_all(&tmp)?;
    let r = compile_in(&tmp, file, t, m["kind"] == "lib", out);
    if std::env::var_os("RJAR_KEEP").is_none() {
        let _ = fs::remove_dir_all(&tmp);
    }
    r
}

fn part(bc: &Path, t: &Target, dlopen: &AtomicBool) -> Res<PathBuf> {
    let ll = bc.with_extension("ll");
    sh(llvm("llvm-dis").arg(bc).arg("-o").arg(&ll))?;
    fs::remove_file(bc)?;
    let ir = fs::read_to_string(&ll)?;
    if ir.lines().any(|l| l.starts_with("declare ") && l.contains("@dlopen(")) {
        dlopen.store(true, Ordering::Relaxed);
    }
    let host = retarget::retarget(&ir, t.arch)?;
    drop(ir);
    fs::write(&ll, host)?;
    // 未使用の宣言を残すと GNU ld が TLS の型違いと誤認するので、どの段階でも落とす
    let src = bc.with_extension("v.bc");
    let passes = if t.opt >= 2 { VECTORIZE } else { "strip-dead-prototypes" };
    sh(llvm("opt").arg(format!("-passes={passes}")).arg(&ll).arg("-o").arg(&src))?;
    fs::remove_file(&ll)?;
    let obj = bc.with_extension("o");
    sh(llvm("llc")
        .args([&format!("-O{}", t.opt), "-relocation-model=pic", "-filetype=obj", "-function-sections", "-data-sections"])
        .arg(&src)
        .arg("-o")
        .arg(&obj))?;
    fs::remove_file(&src)?;
    Ok(obj)
}

fn compile_in(tmp: &Path, file: &Path, t: &Target, lib: bool, out: &Path) -> Res<()> {
    let mut z = open(file)?;
    let mut parts: Vec<(bool, PathBuf)> = vec![];
    let names: Vec<String> = z.file_names().map(String::from).collect();
    for n in names.iter().filter(|n| n.ends_with(".bc")) {
        let p = tmp.join(n.replace('/', "-"));
        fs::write(&p, entry(&mut z, n)?)?;
        parts.push((n.starts_with("c/"), p));
    }
    // 開発機に LLVM がなく未分割のまま届いた場合
    if let [(false, big)] = &parts[..]
        && tools_can_split()
    {
        parts = build::split(big, tmp)?.into_iter().map(|p| (false, p)).collect();
    }
    // 大きいものから処理すると、最後に1つだけ残って待つことが減る
    parts.sort_by_key(|(_, p)| std::cmp::Reverse(fs::metadata(p).map_or(0, |m| m.len())));

    let jobs = std::env::var("RJAR_JOBS")
        .ok()
        .and_then(|s| s.parse().ok())
        .or_else(|| std::thread::available_parallelism().ok().map(|n| n.get()))
        .unwrap_or(1);
    let (next, dlopen, objs) = (AtomicUsize::new(0), AtomicBool::new(false), Mutex::new((vec![], vec![])));
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..jobs.min(parts.len()))
            .map(|_| {
                s.spawn(|| -> Result<(), String> {
                    while let Some((c, p)) = parts.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let o = part(p, t, &dlopen).map_err(|e| {
                            next.store(parts.len(), Ordering::Relaxed); // 残りは始めない
                            e.to_string()
                        })?;
                        let mut g = objs.lock().unwrap();
                        if *c { g.1.push(o) } else { g.0.push(o) }
                    }
                    Ok(())
                })
            })
            .collect();
        hs.into_iter().try_for_each(|h| h.join().expect("変換スレッドが停止"))
    })?;
    let (rust, c) = objs.into_inner().unwrap();
    let c_lib = (!c.is_empty()).then(|| tmp.join("libnative.a"));
    if let Some(a) = &c_lib {
        sh(llvm("llvm-ar").arg("rcs").arg(a).args(&c))?;
    }
    let libc = t.libc.unwrap_or(if lib || dlopen.into_inner() { Libc::Gnu } else { Libc::Musl });
    let exe = tmp.join("a.out");
    runtime::get(t.arch, libc)?.link(&rust, c_lib.as_deref(), lib, tmp, &exe)?;
    // 途中のファイルが見えないよう、同じ場所に置いてから改名する
    let part = out.with_extension(format!("part{}", std::process::id()));
    fs::copy(&exe, &part)?;
    fs::rename(part, out)?;
    Ok(())
}

fn tools_can_split() -> bool {
    crate::tools::has_llvm("llvm-split")
}

/// 変換済みファイルの場所を返す。なければ変換する。
pub fn prepare(file: &Path, t: &Target) -> Res<PathBuf> {
    let mut h = DefaultHasher::new();
    (fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?, t.arch.name(), t.opt).hash(&mut h);
    (t.libc.map(Libc::name), env!("CARGO_PKG_VERSION")).hash(&mut h);
    let dir = cache_dir().join("bin").join(format!("{:016x}", h.finish()));
    let mut name = file.file_stem().unwrap_or("app".as_ref()).to_os_string();
    if manifest(file)?["kind"] == "lib" {
        name.push(".so");
    }
    let exe = dir.join(name);
    if !exe.exists() {
        fs::create_dir_all(&dir)?;
        eprintln!("rjar: {} を初回のみ {} 向けに変換しています…", file.display(), t.arch.name());
        compile(file, t, &exe)?;
    }
    Ok(exe)
}

pub fn run(file: &Path, t: &Target, args: &[String]) -> Res<()> {
    let mut c = Command::new(prepare(file, t)?);
    c.args(args);
    // 実行したプログラムが別の .rjar を読み込むときに、この rjar を使えるようにする
    if std::env::var_os("RJAR_BIN").is_none() {
        c.env("RJAR_BIN", std::env::current_exe()?);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(c.exec().into())
    }
    #[cfg(not(unix))]
    std::process::exit(c.status()?.code().unwrap_or(1))
}
