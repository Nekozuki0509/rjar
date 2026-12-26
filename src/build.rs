//! 開発機側: プロジェクトを std ごと仮想ターゲットへコンパイルし、1つの IR にまとめて梱包する。
use crate::{FORMAT, GUEST, Res, cache_dir, retarget, stub, tools};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

/// std に入れる変更はこの2ファイルだけ。CPU 固有の値を実行側のシムに問い合わせる形にする。
const EDITS: &[(&str, &[(&str, &str)])] = &[
    (
        "core/src/hint.rs",
        &[(
            "target_arch = \"riscv64\" => crate::arch::riscv64::pause(),",
            "target_arch = \"riscv64\" => {
            unsafe extern \"C\" { safe fn __rjar_spin_hint(); }
            __rjar_spin_hint()
        }",
        )],
    ),
    (
        "std/src/sys/personality/gcc.rs",
        &[
            (
                "#[cfg(any(target_arch = \"riscv64\", target_arch = \"riscv32\"))]\nconst UNWIND_DATA_REG",
                "#[cfg(target_arch = \"riscv64\")]\nunsafe extern \"C\" { fn __rjar_unwind_reg(i: i32) -> i32; }\n#[cfg(target_arch = \"riscv32\")]\nconst UNWIND_DATA_REG",
            ),
            ("UNWIND_DATA_REG.0", "__rjar_unwind_reg(0)"),
            ("UNWIND_DATA_REG.1", "__rjar_unwind_reg(1)"),
        ],
    ),
];

fn output(c: &mut Command) -> Res<String> {
    let o = c.output().map_err(|e| format!("{:?} を起動できません: {e}", c.get_program()))?;
    if !o.status.success() {
        return Err(format!("{c:?} が失敗:\n{}", String::from_utf8_lossy(&o.stderr)).into());
    }
    Ok(String::from_utf8(o.stdout)?)
}

fn copy_dir(from: &Path, to: &Path) -> Res<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let dst = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &dst)?;
        } else {
            fs::copy(e.path(), dst)?;
        }
    }
    Ok(())
}

/// rust-src を複製してパッチを当てる。元のツールチェーンは変更しない。
fn patched_std(dir: &Path) -> Res<(PathBuf, String)> {
    let rustc = |a: &[&str]| output(Command::new("rustc").current_dir(dir).args(a));
    let ver = rustc(&["--version"])?.trim().to_string();
    let tag: String = ver.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' }).collect();
    let root = cache_dir().join(format!("std-{FORMAT}-{tag}"));
    if !root.join("ok").exists() {
        let src = PathBuf::from(rustc(&["--print", "sysroot"])?.trim()).join("lib/rustlib/src/rust/library");
        if !src.exists() {
            return Err("std のソースがありません。`rustup component add rust-src` を実行してください".into());
        }
        let _ = fs::remove_dir_all(&root);
        copy_dir(&src, &root.join("library"))?;
        for (file, edits) in EDITS {
            let p = root.join("library").join(file);
            let mut s = fs::read_to_string(&p)?.replace("\r\n", "\n");
            for (a, b) in *edits {
                if !s.contains(a) {
                    return Err(format!("{ver} の {file} にはパッチを適用できません (確認済みは 1.97.0)").into());
                }
                s = s.replace(a, b);
            }
            fs::write(p, s)?;
        }
        fs::write(root.join("ok"), "")?;
    }
    Ok((root.join("library"), ver))
}

#[derive(Default)]
pub struct What {
    pub bin: Option<String>,
    pub test: Option<String>,
    pub lib: bool,
    pub package: Option<String>,
}

struct Unit {
    package: String,
    name: String,
    version: String,
    target_dir: PathBuf,
}

fn pick(dir: &Path, w: &What) -> Res<Unit> {
    let m: serde_json::Value = serde_json::from_str(&output(
        Command::new("cargo").current_dir(dir).args(["metadata", "--no-deps", "--format-version=1"]),
    )?)?;
    let (kinds, want): (&[&str], _) = match w {
        What { lib: true, .. } => (&["lib", "rlib", "cdylib", "dylib"], None),
        What { test: Some(t), .. } => (&["test"], Some(t)),
        _ => (&["bin"], w.bin.as_ref()),
    };
    let mut found = vec![];
    for p in m["packages"].as_array().into_iter().flatten() {
        for t in p["targets"].as_array().into_iter().flatten() {
            let kind = t["kind"][0].as_str().unwrap_or_default();
            if kinds.contains(&kind) && want.is_none_or(|w| t["name"] == **w) && w.package.as_ref().is_none_or(|w| p["name"] == **w) {
                let s = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
                found.push(Unit {
                    package: s(&p["name"]),
                    name: s(&t["name"]),
                    version: s(&p["version"]),
                    target_dir: m["target_directory"].as_str().unwrap_or("target").into(),
                });
            }
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err("対象が見つかりません".into()),
        _ => {
            let l: Vec<_> = found.iter().map(|u| format!("{} (-p {})", u.name, u.package)).collect();
            Err(format!("--bin / -p で1つに絞ってください: {}", l.join(", ")).into())
        }
    }
}

/// IR 中の `@rjar_src_*` に埋め込まれた API 定義を読む。
fn read_api(ll: &str) -> Vec<String> {
    let mut v = vec![];
    for l in ll.lines().filter(|l| l.starts_with("@rjar_src_")) {
        let Some(s) = l.find(" c\"").map(|p| &l[p + 3..]) else { continue };
        let mut b = vec![];
        let mut it = s.bytes();
        while let Some(c) = it.next() {
            match c {
                b'"' => break,
                b'\\' => {
                    let h = [it.next().unwrap_or(b'0'), it.next().unwrap_or(b'0')];
                    b.push(u8::from_str_radix(std::str::from_utf8(&h).unwrap_or("0"), 16).unwrap_or(0));
                }
                c => b.push(c),
            }
        }
        v.push(String::from_utf8_lossy(&b).trim_end_matches('\0').to_string());
    }
    v.sort();
    v
}

/// 1断片あたりのビットコードの目安。小さいほど端末のメモリが減るが、処理の重複は増える。
const SHARD: u64 = 600_000;

pub fn split(bc: &Path, dir: &Path) -> Res<Vec<PathBuf>> {
    let n = fs::metadata(bc)?.len().div_ceil(SHARD).clamp(1, 256);
    if n == 1 {
        return Ok(vec![bc.to_path_buf()]);
    }
    tools::sh(tools::llvm("llvm-split").args(["-j", &n.to_string()]).arg(bc).arg("-o").arg(dir.join("s")))?;
    Ok((0..n).map(|i| dir.join(format!("s{i}"))).collect())
}

pub fn build(dir: &Path, what: What, out: Option<PathBuf>, extra: &[String]) -> Res<()> {
    let (std_src, rustc) = patched_std(dir)?;
    let u = pick(dir, &what)?;
    let target = u.target_dir.join("rjar");
    fs::create_dir_all(&target)?;
    let kind = if what.lib { "lib" } else { "bin" };
    let bc = target.join(format!("{}.{kind}.bc", u.name));
    let native = target.join(format!("{}.{kind}.native", u.name));
    let stub = stubs()?;
    let tool = |n: &str| stub.join(format!("{n}{}", std::env::consts::EXE_SUFFIX));
    let mut flags = vec!["-Clinker-flavor=gcc", "-Clink-self-contained=no", "--cfg", "rustix_use_libc"];
    if what.lib {
        flags.push("-Ctarget-feature=-crt-static");
    }
    let mut c = Command::new("cargo");
    c.current_dir(dir).args(["rustc", "--release", "-p", &u.package, "--target", GUEST]);
    if what.lib {
        c.args(["--lib", "--crate-type=cdylib", "-Zbuild-std=std,panic_unwind"]);
    } else if what.test.is_some() {
        c.args(["--test", &u.name, "-Zbuild-std=std,panic_unwind,test"]);
    } else {
        c.args(["--bin", &u.name, "-Zbuild-std=std,panic_unwind"]);
    }
    let status = c
        .args(["--config", "profile.release.lto=\"fat\"", "--config", "profile.release.codegen-units=1"])
        // デバッグ情報は端末側の時間とメモリを大きく増やす
        .args(["--config", "profile.release.debug=false", "--config", "profile.release.strip=true", "--target-dir"])
        .arg(target.join(kind))
        .args(extra)
        .arg("--")
        .arg(format!("--emit=llvm-bc={}", bc.display()))
        // -Z を安定版で使うための指定
        .env("RUSTC_BOOTSTRAP", "1")
        .env("__CARGO_TESTS_ONLY_SRC_ROOT", &std_src)
        .env("RJAR_NATIVE_DIR", &native)
        .env("CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_MUSL_LINKER", tool("rjar-ld"))
        .env("CC_riscv64gc_unknown_linux_musl", tool("rjar-cc"))
        .env("AR_riscv64gc_unknown_linux_musl", tool("rjar-ar"))
        .env("RANLIB_riscv64gc_unknown_linux_musl", tool("rjar-ranlib"))
        // ページサイズは端末次第 (Raspberry Pi 5 は 16KB)。大きめにしておけばどれでも動く
        .env("JEMALLOC_SYS_WITH_LG_PAGE", "16")
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"))
        .status()?;
    if !status.success() {
        return Err("cargo が失敗しました".into());
    }
    if !bc.exists() {
        return Err(format!("{} がありません。{} を削除して再実行してください", bc.display(), target.display()).into());
    }

    let mut c_parts: Vec<_> = fs::read_dir(&native).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    c_parts.sort();
    let tmp = target.join("split");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;
    let tools_ok = tools::has_llvm("llvm-split") && tools::has_llvm("llvm-dis");
    let mut api = vec![];
    let shards = if tools_ok {
        let shards = split(&bc, &tmp)?;
        // 端末で初めて気付くことがないよう、移植できないコードはここで弾く
        for p in shards.iter().chain(&c_parts) {
            let ll = String::from_utf8(tools::sh(tools::llvm("llvm-dis").arg(p).args(["-o", "-"]))?)?;
            for a in [retarget::Arch::X86_64, retarget::Arch::Aarch64] {
                retarget::retarget(&ll, a)?;
            }
            if what.lib {
                api.extend(read_api(&ll));
            }
        }
        shards
    } else if what.lib {
        return Err("ライブラリの梱包には開発機にも LLVM 22 のツール (RJAR_LLVM) が必要です".into());
    } else {
        eprintln!("rjar: LLVM ツールがないため分割と事前検査を省略します (端末側のメモリ使用が増えます)");
        vec![bc.clone()]
    };

    let out = out.unwrap_or_else(|| PathBuf::from(format!("{}.rjar", u.name)));
    let manifest = serde_json::json!({
        "format": FORMAT, "name": u.name, "version": u.version, "kind": kind,
        "guest": GUEST, "rustc": rustc, "llvm": retarget::LLVM_MAJOR,
        "rust_parts": shards.len(), "c_parts": c_parts.len(), "api": api,
    });
    let mut z = zip::ZipWriter::new(fs::File::create(&out)?);
    let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    z.start_file("rjar.json", o)?;
    z.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;
    for (kind, list) in [("rust", &shards), ("c", &c_parts)] {
        for (i, p) in list.iter().enumerate() {
            z.start_file(format!("{kind}/{i}.bc"), o)?;
            z.write_all(&fs::read(p)?)?;
        }
    }
    z.finish()?;
    let _ = fs::remove_dir_all(&tmp);
    println!("{} ({:.1} MB)", out.display(), fs::metadata(&out)?.len() as f64 / 1e6);
    Ok(())
}

/// 自分自身を各ツールの名前で置く。
fn stubs() -> Res<PathBuf> {
    let me = std::env::current_exe()?;
    let dir = cache_dir().join("stub");
    fs::create_dir_all(&dir)?;
    for n in stub::NAMES {
        let p = dir.join(format!("{n}{}", std::env::consts::EXE_SUFFIX));
        let _ = fs::remove_file(&p);
        fs::copy(&me, p)?;
    }
    Ok(dir)
}
