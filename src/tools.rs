//! 外部ツールの探索と起動。
use crate::{Res, retarget};
use std::{path::PathBuf, process::Command};

pub fn sh(c: &mut Command) -> Res<Vec<u8>> {
    let o = c.output().map_err(|e| format!("{:?} を起動できません: {e}", c.get_program()))?;
    if o.status.success() {
        return Ok(o.stdout);
    }
    Err(format!("{:?} が失敗:\n{}", c.get_program(), String::from_utf8_lossy(&o.stderr)).into())
}

fn find(names: &[String]) -> Option<PathBuf> {
    let v = retarget::LLVM_MAJOR;
    let mut dirs: Vec<PathBuf> = std::env::var_os("RJAR_LLVM").map(PathBuf::from).into_iter().collect();
    dirs.push(format!("/usr/lib/llvm-{v}/bin").into());
    dirs.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
    let exe = std::env::consts::EXE_SUFFIX;
    dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(format!("{n}{exe}")))).find(|p| p.is_file())
}

fn names(tool: &str) -> [String; 2] {
    [format!("{tool}-{}", retarget::LLVM_MAJOR), tool.to_string()]
}

pub fn has_llvm(tool: &str) -> bool {
    find(&names(tool)).is_some()
}

pub fn llvm(tool: &str) -> Command {
    Command::new(find(&names(tool)).unwrap_or_else(|| tool.into()))
}

pub fn linker() -> Command {
    if let Some(l) = std::env::var_os("RJAR_LD") {
        return Command::new(l);
    }
    let [a, b] = names("ld.lld");
    Command::new(find(&[a, b, "ld".into()]).unwrap_or_else(|| "ld".into()))
}

pub fn zig() -> Command {
    if let Some(z) = std::env::var_os("RJAR_ZIG") {
        return Command::new(z);
    }
    if Command::new("zig").arg("version").output().is_ok() {
        return Command::new("zig");
    }
    let mut c = Command::new(if cfg!(windows) { "python" } else { "python3" });
    c.args(["-m", "ziglang"]);
    c
}
