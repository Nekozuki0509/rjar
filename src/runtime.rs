//! 端末側で最後にリンクする部品 (libc・巻き戻し・互換シム)。JVM の実行環境に当たる。
//! zig があればその場で作り、なければ開発機で作ったものを `rjar runtime --install` で入れる。
use crate::{Res, cache_dir, retarget::Arch, tools};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

const SHIM_C: &str = include_str!("../shim/shim.c");
const SYSCALLS: &str = include_str!("../shim/syscalls_x86_64.inc");

#[derive(Clone, Copy, PartialEq)]
pub enum Libc {
    /// 静的リンク。どの Linux でも動く
    Musl,
    /// 端末の glibc に動的リンク。dlopen を使うときに必要
    Gnu,
}

impl Libc {
    pub fn name(self) -> &'static str {
        if self == Self::Musl { "musl" } else { "gnu" }
    }
}

pub struct Runtime {
    dir: PathBuf,
    libc: Libc,
    arch: Arch,
    files: Vec<String>,
}

fn dir_of(arch: Arch, libc: Libc) -> PathBuf {
    cache_dir().join("runtime").join(format!("{}-{}-{}", env!("CARGO_PKG_VERSION"), arch.name(), libc.name()))
}

pub fn get(arch: Arch, libc: Libc) -> Res<Runtime> {
    let dir = dir_of(arch, libc);
    if !dir.join("files").exists() {
        create(&dir, arch, libc)?;
    }
    let files = fs::read_to_string(dir.join("files"))?.lines().map(String::from).collect();
    Ok(Runtime { dir, libc, arch, files })
}

fn create(dir: &Path, arch: Arch, libc: Libc) -> Res<()> {
    let tmp = dir.with_extension(format!("tmp{}", std::process::id()));
    fs::create_dir_all(&tmp)?;
    let glibc = if libc == Libc::Gnu { ".2.31" } else { "" };
    let target = format!("{}-linux-{}{glibc}", arch.name(), libc.name());
    fs::write(tmp.join("shim.c"), SHIM_C)?;
    fs::write(tmp.join("syscalls_x86_64.inc"), SYSCALLS)?;
    let probe = format!("probe{}", std::process::id());
    fs::write(tmp.join(format!("{probe}.c")), format!("int main(void) {{ return {}; }}\n", std::process::id() % 100))?;
    let make = || -> Res<()> {
        tools::sh(
            tools::zig()
                .args(["cc", "-target", &target, "-O2", "-g0", "-fPIC", "-fvisibility=hidden", "-ffunction-sections", "-fno-sanitize=all", "-c"])
                .arg(tmp.join("shim.c"))
                .arg("-o")
                .arg(tmp.join("shim.o")),
        )?;
        // zig が ld に渡すファイルを、そのまま部品として写し取る
        let o = tools::zig()
            .env("ZIG_VERBOSE_LINK", "1")
            .args(["cc", "-target", &target, "-g0"])
            .arg(tmp.join(format!("{probe}.c")))
            .args(["-lunwind", "-o"])
            .arg(tmp.join("probe.out"))
            .output()?;
        let log = String::from_utf8_lossy(&o.stderr).to_string();
        let line = log.lines().rfind(|l| l.starts_with("ld.lld ") && l.contains("probe.out")).ok_or(format!("zig のリンク手順を読み取れません:\n{log}"))?;
        let mut files = vec!["shim.o".to_string()];
        for t in line.split(' ') {
            let p = Path::new(t);
            let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
            let wanted = name.ends_with(".o") || name.ends_with(".a") || name.contains(".so.");
            if wanted && p.is_file() && !name.starts_with("probe") && !name.contains("ubsan") {
                fs::copy(p, tmp.join(&name))?;
                files.push(name);
            }
        }
        for f in ["shim.c", "syscalls_x86_64.inc", "probe.out", &format!("{probe}.c")] {
            let _ = fs::remove_file(tmp.join(f));
        }
        fs::write(tmp.join("files"), files.join("\n"))?;
        Ok(())
    };
    if let Err(e) = make() {
        let _ = fs::remove_dir_all(&tmp);
        return Err(format!(
            "{} ({}) 用の実行環境を作れません。zig を入れるか、開発機で `rjar runtime --target {} -o rt.zip` を実行し、端末で `rjar runtime --install rt.zip` してください\n{e}",
            arch.name(), libc.name(), arch.name()
        ).into());
    }
    let _ = fs::remove_dir_all(dir);
    fs::rename(tmp, dir)?;
    Ok(())
}

pub fn export(arch: Arch, out: &Path) -> Res<()> {
    let mut z = zip::ZipWriter::new(fs::File::create(out)?);
    let o = zip::write::SimpleFileOptions::default();
    for libc in [Libc::Musl, Libc::Gnu] {
        let r = get(arch, libc)?;
        let base = r.dir.file_name().unwrap_or_default().to_string_lossy().to_string();
        for f in fs::read_dir(&r.dir)? {
            let f = f?;
            z.start_file(format!("{base}/{}", f.file_name().to_string_lossy()), o)?;
            z.write_all(&fs::read(f.path())?)?;
        }
    }
    z.finish()?;
    Ok(())
}

pub fn install(file: &Path) -> Res<()> {
    let mut z = zip::ZipArchive::new(fs::File::open(file)?)?;
    for i in 0..z.len() {
        let mut e = z.by_index(i)?;
        let name = e.enclosed_name().ok_or("不正なパスを含む zip です")?;
        let p = cache_dir().join("runtime").join(name);
        fs::create_dir_all(p.parent().unwrap_or(Path::new(".")))?;
        let mut v = vec![];
        e.read_to_end(&mut v)?;
        fs::write(p, v)?;
    }
    Ok(())
}

impl Runtime {
    pub fn link(&self, objs: &[PathBuf], c_lib: Option<&Path>, shared: bool, tmp: &Path, out: &Path) -> Res<()> {
        let mut c: Command = tools::linker();
        c.args(["-m", if self.arch == Arch::X86_64 { "elf_x86_64" } else { "aarch64linux" }]);
        c.args(["--eh-frame-hdr", "--gc-sections", "-s", "-z", "noexecstack", "-z", "relro", "-z", "now", "-o"]).arg(out);
        if shared {
            // 他のライブラリや本体と記号が混ざらないよう、公開するのは rjar_* だけにする
            let v = tmp.join("exports");
            fs::write(&v, "{ global: rjar_*; local: *; };\n")?;
            c.args(["-shared", "-Bsymbolic", "--version-script"]).arg(v);
        } else if self.libc == Libc::Musl {
            c.args(["-static", "-z", "stack-size=1048576"]);
        } else {
            let ld = if self.arch == Arch::X86_64 { "/lib64/ld-linux-x86-64.so.2" } else { "/lib/ld-linux-aarch64.so.1" };
            c.args(["--dynamic-linker", ld]);
        }
        let (crt, libs): (Vec<_>, Vec<_>) = self.files.iter().partition(|f| *f == "crt1.o");
        if !shared {
            c.args(crt.iter().map(|f| self.dir.join(f)));
        }
        c.args(objs);
        c.args(["--as-needed", "--start-group"]).args(c_lib).args(libs.iter().map(|f| self.dir.join(f))).arg("--end-group");
        tools::sh(&mut c)?;
        Ok(())
    }
}
