mod build;
mod native;
mod retarget;
mod runtime;
mod stub;
mod tools;

use retarget::Arch;
use runtime::Libc;
use std::{path::PathBuf, process::exit};

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;
pub const FORMAT: u64 = 2;
/// 仮想ターゲット: LP64 little-endian / asm-generic Linux / musl
pub const GUEST: &str = "riscv64gc-unknown-linux-musl";

const USAGE: &str = "\
開発機:
  rjar build    [-C DIR] [-p PKG] [--bin NAME | --lib | --test NAME] [-o OUT] [-- cargo引数...]
  rjar runtime  --target x86_64|aarch64 -o RT.zip    zig のない端末に渡す部品を作る
端末:
  rjar run      [-O0|-O1|-O2] APP.rjar [アプリの引数...]
  rjar prepare  [-O0|-O1|-O2] FILE.rjar              変換だけ済ませ、結果の場所を表示
  rjar runtime  --install RT.zip
共通:
  rjar native   [-O0|-O1|-O2] [--target CPU] [--libc musl|gnu] [-o OUT] FILE.rjar
  rjar bindings LIB.rjar                             読み込む側に貼る Rust コードを表示
  rjar info     FILE.rjar

環境変数:
  RJAR_LLVM   LLVM 22 のツール (llc, opt, llvm-dis, llvm-ar, llvm-split) のあるディレクトリ
  RJAR_LD     リンカ (省略時は ld.lld、なければ ld)
  RJAR_ZIG    zig (省略時は zig、なければ python3 -m ziglang)
  RJAR_JOBS   並列数。1 にすると最もメモリを使わない
  RJAR_CACHE  キャッシュの場所";

pub fn cache_dir() -> PathBuf {
    let env = |k| std::env::var_os(k).map(PathBuf::from);
    env("RJAR_CACHE")
        .or_else(|| env("XDG_CACHE_HOME").map(|p| p.join("rjar")))
        .or_else(|| env("LOCALAPPDATA").map(|p| p.join("rjar")))
        .or_else(|| env("HOME").map(|p| p.join(".cache/rjar")))
        .unwrap_or_else(|| std::env::temp_dir().join("rjar"))
}

fn main() {
    let argv0 = PathBuf::from(std::env::args_os().next().unwrap_or_default());
    if let Some(n) = argv0.file_stem().and_then(|s| s.to_str()).filter(|n| stub::NAMES.contains(n)) {
        exit(stub::dispatch(n));
    }
    if let Err(e) = cli() {
        eprintln!("rjar: {e}");
        exit(1);
    }
}

fn cli() -> Res<()> {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_default();
    let (mut dir, mut out, mut arch, mut file, mut install) = (PathBuf::from("."), None, None, None, None);
    let (mut what, mut opt, mut libc, mut rest) = (build::What::default(), 2u8, None, vec![]);
    while let Some(a) = args.next() {
        let mut val = || args.next().ok_or(format!("{a} には値が必要です"));
        match a.as_str() {
            "-C" => dir = val()?.into(),
            "-p" => what.package = Some(val()?),
            "--bin" => what.bin = Some(val()?),
            "--test" => what.test = Some(val()?),
            "--lib" => what.lib = true,
            "-o" => out = Some(PathBuf::from(val()?)),
            "--install" => install = Some(PathBuf::from(val()?)),
            "--target" => arch = Some(Arch::parse(&val()?)?),
            "--libc" => {
                libc = Some(match val()?.as_str() {
                    "musl" => Libc::Musl,
                    "gnu" => Libc::Gnu,
                    x => return Err(format!("不明な libc: {x}").into()),
                })
            }
            "-O0" | "-O1" | "-O2" => opt = a.as_bytes()[2] - b'0',
            "--" => rest.extend(args.by_ref()),
            _ if a.starts_with('-') => return Err(format!("不明なオプション: {a}\n{USAGE}").into()),
            _ => {
                file = Some(PathBuf::from(&a));
                if cmd == "run" {
                    rest.extend(args.by_ref());
                }
            }
        }
    }
    let need = || file.clone().ok_or("rjar ファイルを指定してください");
    let arch = || arch.map_or_else(Arch::host, Ok);
    match cmd.as_str() {
        "build" => return build::build(&dir, what, out, &rest),
        "run" => return native::run(&need()?, &native::Target { arch: Arch::host()?, opt, libc }, &rest),
        "prepare" => println!("{}", native::prepare(&need()?, &native::Target { arch: Arch::host()?, opt, libc })?.display()),
        "native" => {
            let (f, arch) = (need()?, arch()?);
            let out = out.unwrap_or_else(|| f.with_extension(arch.name()));
            native::compile(&f, &native::Target { arch, opt, libc }, &out)?;
            println!("{}", out.display());
        }
        "runtime" => match (install, out) {
            (Some(f), _) => runtime::install(&f)?,
            (_, Some(o)) => runtime::export(arch()?, &o)?,
            _ => return Err("-o か --install を指定してください".into()),
        },
        "info" => println!("{}", serde_json::to_string_pretty(&native::manifest(&need()?)?)?),
        "bindings" => bindings(&native::manifest(&need()?)?)?,
        _ => println!("{USAGE}"),
    }
    Ok(())
}

fn bindings(m: &serde_json::Value) -> Res<()> {
    let api: Vec<&str> = m["api"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).collect();
    if api.is_empty() {
        return Err("公開 API がありません (rjar_api::export! を使ったライブラリだけが対象です)".into());
    }
    let (fns, types): (Vec<_>, Vec<_>) = api.into_iter().partition(|s| s.starts_with("fn "));
    if !types.is_empty() {
        println!("rjar_api::wire! {{");
        types.iter().for_each(|t| println!("    {t}"));
        println!("}}\n");
    }
    let name: String = m["name"].as_str().unwrap_or("Lib").split(['-', '_']).map(|w| {
        let mut c = w.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    }).collect();
    println!("rjar_api::import! {{\n    pub struct {name} {{");
    fns.iter().for_each(|f| println!("        {f};"));
    println!("    }}\n}}");
    Ok(())
}
