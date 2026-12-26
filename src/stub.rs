//! build 中に rustc / cc クレートから呼ばれる「なりすまし」ツール。
//! 自分自身を別名でコピーして使うので、開発機に RISC-V 用ツールチェーンは要らない。
use crate::{Res, tools};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const NAMES: [&str; 4] = ["rjar-ld", "rjar-cc", "rjar-ar", "rjar-ranlib"];

pub fn dispatch(name: &str) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match name {
        "rjar-ld" => link(args).map(|_| 0),
        "rjar-cc" => cc(args),
        "rjar-ar" => pass("ar", &args),
        _ => Ok(0),
    };
    r.unwrap_or_else(|e| {
        eprintln!("rjar: {e}");
        1
    })
}

fn pass(tool: &str, args: &[String]) -> Res<i32> {
    Ok(tools::zig().arg(tool).args(args).status()?.code().unwrap_or(1))
}

/// C を仮想ターゲットのビットコードにする。
fn cc(args: Vec<String>) -> Res<i32> {
    let compile = args.iter().any(|a| a == "-c");
    if compile && let Some(s) = args.iter().find(|a| [".s", ".S", ".cc", ".cpp", ".cxx"].iter().any(|e| a.ends_with(e))) {
        return Err(format!("{s}: アセンブリと C++ は CPU 非依存にできないため未対応です").into());
    }
    let mut c = tools::zig();
    c.args(["cc", "-target", "riscv64-linux-musl"]);
    let mut skip = false;
    c.args(args.iter().filter(|a| {
        if std::mem::take(&mut skip) {
            return false;
        }
        skip = matches!(a.as_str(), "-target" | "-arch");
        !(skip || ["-march=", "-mabi=", "-mcmodel=", "-mcpu=", "-mtune=", "--target=", "-g", "-flto"].iter().any(|p| a.starts_with(p)))
    }));
    c.args(["-fno-sanitize=all", "-g0", "-D__rjar__=1"]);
    if compile {
        c.arg("-emit-llvm");
    }
    Ok(c.status()?.code().unwrap_or(1))
}

fn is_bitcode(b: &[u8]) -> bool {
    b.starts_with(b"BC\xC0\xDE")
}

/// ar 形式の書庫から (名前, 中身) を取り出す。
fn members(d: &[u8]) -> Vec<(String, &[u8])> {
    let mut v = vec![];
    let mut long: &[u8] = &[];
    let mut p = 8;
    while d.starts_with(b"!<arch>\n") && p + 60 <= d.len() {
        let field = |a: usize, b: usize| String::from_utf8_lossy(&d[p + a..p + b]).trim_end().to_string();
        let (name, size) = (field(0, 16), field(48, 58).parse::<usize>().unwrap_or(0));
        let mut body = &d[p + 60..(p + 60 + size).min(d.len())];
        p += 60 + size + size % 2;
        if name == "//" {
            long = body;
        } else if let Some(n) = name.strip_prefix("#1/").and_then(|n| n.parse::<usize>().ok()) {
            let (n, rest) = body.split_at(n.min(body.len()));
            body = rest;
            v.push((String::from_utf8_lossy(n).trim_end_matches('\0').to_string(), body));
        } else if let Some(o) = name.strip_prefix('/').and_then(|n| n.parse::<usize>().ok()) {
            let s = long.get(o..).unwrap_or_default();
            let e = s.iter().position(|b| *b == b'\n').unwrap_or(s.len());
            v.push((String::from_utf8_lossy(&s[..e]).trim_end_matches('/').to_string(), body));
        } else {
            v.push((name.trim_end_matches('/').to_string(), body));
        }
    }
    v
}

/// 最終リンクの代わり。Rust 部分は --emit=llvm-bc で得るので、ここでは C 由来の部品だけを集める。
fn link(mut args: Vec<String>) -> Res<()> {
    // Windows などでは引数が @ファイル で渡ることがある
    if let Some(f) = args.iter().find_map(|a| a.strip_prefix('@')) {
        args = fs::read_to_string(f)?.lines().map(|l| l.trim_matches('"').replace("\\\\", "\\")).collect();
    }
    let out = args.iter().position(|a| a == "-o").and_then(|i| args.get(i + 1)).cloned();
    let dirs: Vec<&Path> = args.iter().zip(args.iter().skip(1)).filter(|(a, _)| *a == "-L").map(|(_, d)| Path::new(d)).collect();
    let mut files: Vec<PathBuf> = vec![];
    for a in &args {
        if let Some(n) = a.strip_prefix("-l") {
            files.extend(dirs.iter().map(|d| d.join(format!("lib{n}.a"))).find(|p| p.exists()));
        } else if !a.starts_with('-') && [".rlib", ".a", ".o"].iter().any(|e| a.ends_with(e)) && Some(a) != out.as_ref() {
            files.push(a.into());
        }
    }
    files.dedup();
    if let Some(dir) = std::env::var_os("RJAR_NATIVE_DIR").map(PathBuf::from) {
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        let mut n = 0;
        for f in &files {
            let d = fs::read(f)?;
            let stem = f.file_name().unwrap_or_default().to_string_lossy().to_string();
            let items = if is_bitcode(&d) { vec![(stem.clone(), &d[..])] } else { members(&d) };
            for (name, body) in items {
                if name.contains(".rcgu.") || name.ends_with(".rmeta") {
                    continue;
                }
                if is_bitcode(body) {
                    fs::write(dir.join(format!("{n:04}.bc")), body)?;
                    n += 1;
                } else if body.starts_with(b"\x7fELF") && !stem.starts_with("libcompiler_builtins") {
                    return Err(format!("{stem} の {name} は機械語なので CPU 非依存にできません").into());
                }
            }
        }
    }
    if let Some(o) = out {
        fs::write(o, "")?;
    }
    Ok(())
}
