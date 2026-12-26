//! 仮想ターゲット用の LLVM IR (テキスト) を、実際の CPU 用に書き換える。
use crate::Res;

pub const LLVM_MAJOR: u32 = 22;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    pub fn parse(s: &str) -> Res<Self> {
        match s.split('-').next() {
            Some("x86_64") => Ok(Self::X86_64),
            Some("aarch64") => Ok(Self::Aarch64),
            _ => Err(format!("未対応の CPU: {s} (x86_64 / aarch64 のみ)").into()),
        }
    }
    pub fn host() -> Res<Self> {
        // rjar 自身が .rjar として動く場合もあるので、uname を優先する
        let u = std::process::Command::new("uname").arg("-m").output();
        match u {
            Ok(o) if o.status.success() => Self::parse(String::from_utf8_lossy(&o.stdout).trim()),
            _ => Self::parse(std::env::consts::ARCH),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }
    pub fn triple(self) -> String {
        format!("{}-unknown-linux-musl", self.name())
    }
    fn data_layout(self) -> &'static str {
        match self {
            Self::X86_64 => "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128",
            Self::Aarch64 => "e-m:e-p270:32:32-p271:32:32-p272:64:64-i8:8:32-i16:16:32-i64:64-i128:128-n32:64-S128-Fn32",
        }
    }
}

/// CPU によって構造体や定数が違う libc 関数。シム側の __rjar_* に向ける。
const SHIMMED: &[&str] = &[
    "stat", "lstat", "fstat", "fstatat", "epoll_ctl", "epoll_wait", "epoll_pwait",
    "pthread_attr_init", "pthread_getattr_np", "pthread_mutex_init",
    "fegetround", "fesetround", "feclearexcept", "feraiseexcept", "fetestexcept",
    // 可変長引数 (guest の va 領域へのポインタを最後の引数で受ける)
    "open", "openat", "fcntl", "ioctl", "prctl", "syscall", "mremap", "sem_open", "execl", "execlp",
    "printf", "fprintf", "sprintf", "snprintf", "dprintf", "asprintf", "scanf", "fscanf", "sscanf",
    "syslog", "err", "errx", "warn", "warnx",
    // va_list を受け取るもの
    "vprintf", "vfprintf", "vsprintf", "vsnprintf", "vdprintf", "vasprintf", "vscanf", "vfscanf",
    "vsscanf", "vsyslog",
];
/// CPU 依存だがシムが未実装のもの。黙って壊れるより止める。
const UNSUPPORTED: &[&str] = &[
    "ptrace", "getcontext", "setcontext", "makecontext", "swapcontext", "msgctl", "semctl", "shmctl",
    "clone", "ftw", "nftw", "fts_open", "open_by_handle_at", "epoll_pwait2", "fegetenv", "fesetenv",
    "feholdexcept", "feupdateenv", "vwprintf", "vfwprintf", "vswprintf",
];

fn ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$' | b'-')
}

/// `(` の位置から対応する `)` の位置を返す。
fn close_paren(s: &str, open: usize) -> Option<usize> {
    let (mut depth, mut quoted) = (0, false);
    for (i, b) in s.bytes().enumerate().skip(open) {
        match b {
            b'"' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_args(s: &str) -> Vec<&str> {
    let (mut depth, mut quoted, mut from, mut v) = (0i32, false, 0, vec![]);
    for (i, b) in s.bytes().enumerate() {
        match b {
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' | b'>' => depth -= 1,
            b',' if depth == 0 => {
                v.push(s[from..i].trim());
                from = i + 1;
            }
            _ => {}
        }
    }
    if !s[from..].trim().is_empty() {
        v.push(s[from..].trim());
    }
    v
}

/// `i32 noundef signext %5` を (型, 値) に分ける。
fn split_type(arg: &str) -> (&str, &str) {
    let end = match arg.as_bytes().first() {
        Some(b'[' | b'{' | b'<') => {
            let mut depth = 0;
            arg.bytes()
                .position(|b| {
                    depth += matches!(b, b'[' | b'{' | b'<') as i32 - matches!(b, b']' | b'}' | b'>') as i32;
                    depth == 0
                })
                .map_or(arg.len(), |p| p + 1)
        }
        _ => arg.find(' ').unwrap_or(arg.len()),
    };
    let (ty, mut v) = (&arg[..end], arg[end..].trim_start());
    const WORDS: &[&str] = &[
        "noundef", "signext", "zeroext", "nonnull", "inreg", "noalias", "nocapture", "readonly", "writeonly",
        "readnone", "returned", "nofree", "nest", "immarg", "dead_on_unwind", "writable",
    ];
    const CALLS: &[&str] = &["dereferenceable", "dereferenceable_or_null", "captures", "range", "nofpclass", "initializes", "align", "dead_on_return"];
    loop {
        let e = v.bytes().position(|b| !(b.is_ascii_alphanumeric() || b == b'_')).unwrap_or(v.len());
        let (word, rest) = (&v[..e], &v[e..]);
        if WORDS.contains(&word) || (word == "dead_on_return" && !rest.starts_with('(')) {
            v = rest.trim_start();
        } else if word == "align" && rest.starts_with(' ') {
            v = rest[1..].split_once(' ').map_or("", |x| x.1);
        } else if CALLS.contains(&word) && rest.starts_with('(') {
            v = close_paren(rest, 0).map_or("", |c| rest[c + 1..].trim_start());
        } else {
            return (ty, v);
        }
    }
}

struct Cx {
    arch: Arch,
    /// このモジュール自身が定義している関数 (libc と同名でも差し替えない)
    defined: Vec<String>,
    bad: Vec<String>,
    /// 現在の関数で使う可変長引数バッファの大きさ (8バイト単位)
    slots: usize,
    tmp: usize,
}

impl Cx {
    /// 文字列リテラルの外にある `@name` を差し替える。
    fn rename(&self, line: &str, out: &mut String) {
        let b = line.as_bytes();
        let (mut i, mut from, mut quoted) = (0, 0, false);
        while i < b.len() {
            match b[i] {
                b'"' => quoted = !quoted,
                b'@' if !quoted => {
                    let s = i + 1;
                    let mut e = s;
                    while e < b.len() && ident(b[e]) {
                        e += 1;
                    }
                    let n = &line[s..e];
                    if SHIMMED.contains(&n) && !self.defined.iter().any(|d| d == n) {
                        out.push_str(&line[from..s]);
                        out.push_str("__rjar_");
                        from = s;
                    }
                    i = e;
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        out.push_str(&line[from..]);
    }

    /// 可変長引数の受け渡しは CPU ごとに全く違う。guest の約束 (8バイト刻みで並べた領域への
    /// ポインタ) を明示的な最後の引数に直し、どの CPU でも普通の関数呼び出しにする。
    fn variadic_call(&mut self, line: &str, out: &mut String) -> Option<String> {
        let line = line.replacen("notail call ", "call ", 1);
        if let Some(p) = line.find(" (...) ") {
            // 引数宣言のない古い C の関数。実際の引数だけを持つ普通の呼び出しにする
            return Some(format!("{}{}", &line[..p], &line[p + 6..]));
        }
        let p = line.find(", ...) ")?;
        let fixed = {
            let open = line[..p].rfind(" (")? + 1;
            split_args(&line[open + 1..p]).len()
        };
        let callee = p + 7;
        let open = if line[callee..].starts_with("@\"") {
            callee + 2 + line[callee + 2..].find('"')? + 1
        } else {
            callee + line[callee..].find('(')?
        };
        let close = close_paren(&line, open)?;
        if line[..p].contains("musttail ") {
            self.bad.push("musttail を使う可変長引数の呼び出し".into());
        }
        let args = split_args(&line[open + 1..close]);
        let mut slot = 0;
        for a in &args[fixed.min(args.len())..] {
            let (ty, val) = split_type(a);
            let bits: Option<u32> = ty.strip_prefix('i').and_then(|n| n.parse().ok());
            let (ty, val, size) = match (ty, bits) {
                (_, Some(n)) if n < 64 => {
                    let ext = if a.contains(" zeroext ") { "zext" } else { "sext" };
                    self.tmp += 1;
                    *out += &format!("  %rjar.x{} = {ext} {ty} {val} to i64\n", self.tmp);
                    ("i64".to_string(), format!("%rjar.x{}", self.tmp), 1)
                }
                (_, Some(64)) | ("ptr" | "double", _) => (ty.into(), val.into(), 1),
                (_, Some(128)) | ("fp128", _) => {
                    slot += slot % 2;
                    if ty == "fp128" && self.arch == Arch::X86_64 && line[callee..].starts_with('@') && SHIMMED.contains(&&line[callee + 1..open]) {
                        self.bad.push(format!("{} に long double を渡す呼び出し (x86_64)", &line[callee + 1..open]));
                    }
                    (ty.into(), val.into(), 2)
                }
                ("[2 x i64]", _) => (ty.into(), val.into(), 2),
                _ => {
                    self.bad.push(format!("可変長引数の型 {ty}"));
                    return None;
                }
            };
            self.tmp += 1;
            let t = self.tmp;
            *out += &format!("  %rjar.p{t} = getelementptr i8, ptr %rjar.buf, i64 {}\n  store {ty} {val}, ptr %rjar.p{t}, align 8\n", slot * 8);
            slot += size;
        }
        self.slots = self.slots.max(slot.max(6)); // prctl / syscall は常に数個読むため
        let head = line[..p].replacen("tail call ", "call ", 1);
        let name = self.variadic_name(&line[callee..open]);
        let fixed = args[..fixed.min(args.len())].join(", ");
        Some(format!("{head}, ptr) {name}({fixed}, ptr %rjar.buf){}", &line[close + 1..]))
    }

    /// シムにない可変長引数の関数は別名にする。libc の同名関数へ誤って届かず、リンクエラーになる。
    fn variadic_name(&self, callee: &str) -> String {
        match callee.strip_prefix('@') {
            Some(n) if !n.starts_with('"') && (!SHIMMED.contains(&n) || self.defined.iter().any(|d| d == n)) => format!("@__rjar_v_{n}"),
            _ => callee.to_string(),
        }
    }
}

/// RISC-V では「32bit 値は 64bit に符号拡張済み」という約束があり、IR に signext として残る。
/// x86_64 / aarch64 の C 側はこれを守らないので、C から値を受け取る位置の印を外す。
fn relax_extension(line: &str) -> String {
    let strip = |s: &str| s.replace(" signext ", " ").replace(" zeroext ", " ");
    if line.starts_with("define ") {
        // C から呼ばれうる関数の引数
        if let Some(p) = line.find('@').and_then(|a| line[a..].find('(').map(|p| a + p)) {
            return format!("{}{}", &line[..p], strip(&line[p..].replacen('(', "( ", 1)));
        }
    }
    for kw in ["call ", "invoke ", "declare "] {
        // 戻り値
        let Some(k) = line.find(kw) else { continue };
        if line[..k].contains('"') {
            continue;
        }
        let e = line[k..].find(['@', '%', '(']).map_or(line.len(), |e| k + e);
        return format!("{}{}{}", &line[..k], strip(&line[k..e]), &line[e..]);
    }
    line.to_string()
}

fn drop_attr(line: &str, key: &str, with: &str) -> String {
    let pat = format!("\"{key}\"=\"");
    match line.find(&pat) {
        Some(s) => {
            let e = s + pat.len() + line[s + pat.len()..].find('"').unwrap_or(0) + 1;
            format!("{}{with}{}", &line[..s], &line[e..])
        }
        None => line.to_string(),
    }
}

/// コメントだけの asm (最適化を止めるための常套句) なら、そのコメントを返す。
fn comment_asm(line: &str) -> Option<&str> {
    let t = line[line.find(" asm ")?..].split('"').nth(1)?;
    (t.starts_with('#') && !t.contains("\\0A") && !t.contains(';')).then_some(t)
}

fn symbol(line: &str) -> &str {
    let s = line.split_once('@').map_or("", |s| s.1);
    &s[..s.bytes().position(|b| !ident(b)).unwrap_or(s.len())]
}

pub fn retarget(ir: &str, arch: Arch) -> Res<String> {
    let mut out = String::with_capacity(ir.len() + ir.len() / 16);
    let defined = ir.lines().filter(|l| l.starts_with("define ")).map(symbol).filter(|n| SHIMMED.contains(n)).map(String::from).collect();
    let mut cx = Cx { arch, defined, bad: vec![], slots: 0, tmp: 0 };
    let mut entry = None; // 現在の関数の先頭 (バッファの alloca を入れる場所)
    let mut variadic = std::collections::HashSet::new(); // 可変長引数の guest 関数。アドレス参照も改名する
    for l in ir.lines().filter(|l| (l.starts_with("define ") || l.starts_with("declare ")) && l.contains(", ...)")) {
        let n = symbol(l);
        if l.starts_with("define ") || !SHIMMED.contains(&n) {
            variadic.insert(format!("@{n}"));
        }
    }
    for line in ir.lines() {
        if line.starts_with("target datalayout") {
            out += &format!("target datalayout = \"{}\"", arch.data_layout());
        } else if line.starts_with("target triple") {
            out += &format!("target triple = \"{}\"", arch.triple());
        } else if line.starts_with("attributes #") {
            out += &drop_attr(&drop_attr(&drop_attr(line, "target-cpu", "\"rjar\""), "target-features", ""), "tune-cpu", "");
        } else if line.starts_with('!') {
            // モジュールフラグのうち RISC-V 固有のもの
            if ["!\"target-abi\"", "!\"Code Model\"", "!\"riscv-isa\"", "!\"SmallDataLimit\""].iter().any(|f| line.contains(f)) {
                let n = line.split(' ').next().unwrap_or_default();
                out += &format!("{n} = !{{i32 1, !\"rjar.{}\", i32 1}}", &n[1..]);
            } else {
                out += line;
            }
        } else if line.starts_with("module asm") {
            cx.bad.push(format!("global_asm!: {line}"));
        } else if line == "}" {
            if let Some(at) = entry.take()
                && cx.slots > 0
            {
                out.insert_str(at, &format!("  %rjar.buf = alloca [{} x i64], align 16\n", cx.slots));
            }
            out += line;
        } else {
            if let Some(p) = line.find(" asm ") {
                let t = line[p..].split('"').nth(1).unwrap_or_default();
                if !t.is_empty() && !line[..p].contains('"') && comment_asm(line).is_none() {
                    cx.bad.push(format!("asm!: {t}"));
                }
            }
            let mut line = std::borrow::Cow::Borrowed(line);
            // 大域変数の行。中の文字列定数に命令そっくりの文章があっても触らない
            let global = line.starts_with('@');
            if let Some(t) = comment_asm(&line).filter(|_| !global) {
                line = line.replacen(t, "", 1).into();
            }
            if line.starts_with("declare ") {
                let name = symbol(&line).to_string();
                if name.starts_with("llvm.riscv.") || UNSUPPORTED.contains(&&*name) {
                    cx.bad.push(format!("CPU 依存の関数: {name}"));
                }
                if arch == Arch::X86_64 && line.contains("fp128") && !name.starts_with("llvm.") && !["__", "_R", "_ZN"].iter().any(|p| name.starts_with(p)) && !name.ends_with("f128") {
                    cx.bad.push(format!("long double を使う libc 関数 (x86_64): {name}"));
                }
            }
            let decl = global || line.starts_with("declare ") || line.starts_with("define ");
            if decl && !global && line.contains(", ...)") {
                line = line.replacen(", ...)", if line.starts_with("declare ") { ", ptr)" } else { ", ptr %rjar.va)" }, 1).into();
            } else if !decl && line.contains("...) ") && (line.contains("call ") || line.contains("invoke ")) {
                if let Some(l) = cx.variadic_call(&line, &mut out) {
                    line = l.into();
                }
            } else if let Some(p) = line.find("@llvm.va_start.p0(ptr ").or_else(|| line.find("@llvm.va_copy.p0(ptr ")).filter(|_| !decl) {
                let open = line[p..].find('(').unwrap() + p;
                let args: Vec<&str> = split_args(&line[open + 1..close_paren(&line, open).unwrap_or(line.len())]).iter().map(|a| split_type(a).1).collect();
                if let [dst] = args[..] {
                    out += &format!("  store ptr %rjar.va, ptr {dst}, align 8\n");
                } else {
                    cx.tmp += 1;
                    out += &format!("  %rjar.c{0} = load ptr, ptr {1}, align 8\n  store ptr %rjar.c{0}, ptr {2}, align 8\n", cx.tmp, args[1], args[0]);
                }
                continue;
            } else if line.contains("@llvm.va_end.p0(") && !decl {
                continue;
            }
            if !variadic.is_empty() && line.contains('@') {
                for v in &variadic {
                    // `@name` が単独の識別子として現れる箇所だけ
                    let mut from = 0;
                    while let Some(p) = line[from..].find(v.as_str()).map(|p| p + from) {
                        let e = p + v.len();
                        if line.as_bytes().get(e).is_some_and(|b| ident(*b)) || line[..p].matches('"').count() % 2 == 1 {
                            from = e;
                            continue;
                        }
                        line = format!("{}@__rjar_v_{}{}", &line[..p], &v[1..], &line[e..]).into();
                        from = e;
                    }
                }
            }
            if global {
                cx.rename(&line, &mut out);
            } else if line.contains('@') || line.contains("call ") || line.contains("invoke ") {
                cx.rename(&relax_extension(&line), &mut out);
            } else {
                out += &line;
            }
            if line.starts_with("define ") {
                (cx.slots, cx.tmp) = (0, 0);
                entry = Some(out.len() + 1);
            } else if entry == Some(out.len() - line.len()) && line.split(';').next().unwrap_or_default().trim_end().ends_with(':') {
                entry = Some(out.len() + 1); // 先頭ブロックに名前がある場合
            }
        }
        out.push('\n');
    }
    cx.bad.sort();
    cx.bad.dedup();
    if !cx.bad.is_empty() {
        cx.bad.truncate(10);
        return Err(format!("移植できないコードが含まれています:\n  {}", cx.bad.join("\n  ")).into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(l: &str) -> String {
        retarget(l, Arch::X86_64).unwrap().trim_end().to_string()
    }

    #[test]
    fn return_extension_is_removed_but_arguments_stay() {
        assert_eq!(
            one("  %1 = call noundef signext i32 @close(i32 noundef signext %0)"),
            "  %1 = call noundef i32 @close(i32 noundef signext %0)"
        );
        assert_eq!(one("  %1 = call signext i32 %f(i32 signext %0)"), "  %1 = call i32 %f(i32 signext %0)");
    }

    #[test]
    fn callback_arguments_lose_extension() {
        assert_eq!(one("define void @h(i32 noundef signext %0) {"), "define void @h( i32 noundef %0) {");
        assert_eq!(one("define void @h(i32 signext %0, i8 zeroext %1) {"), "define void @h( i32 %0, i8 %1) {");
    }

    #[test]
    fn only_exact_libc_names_are_renamed() {
        assert_eq!(one("  call void @open(ptr @opened, ptr @stat)"), "  call void @__rjar_open(ptr @opened, ptr @__rjar_stat)");
        assert_eq!(one("@x = constant [5 x i8] c\"@open\""), "@x = constant [5 x i8] c\"@open\"");
    }

    #[test]
    fn real_asm_is_rejected_and_barriers_pass() {
        assert!(retarget("  call void asm sideeffect \"ecall\", \"\"()", Arch::X86_64).is_err());
        assert!(retarget("  call void asm sideeffect \"\", \"~{memory}\"()", Arch::X86_64).is_ok());
    }

    #[test]
    fn variadic_definition_and_call() {
        let ir = "define i32 @my(ptr %0, ...) {\n  %2 = alloca ptr\n  call void @llvm.va_start.p0(ptr nonnull %2)\n  %3 = tail call signext i32 (ptr, ...) @printf(ptr noundef %0, i32 noundef signext 3, double %x), !dbg !1\n  ret i32 %3\n}";
        let o = retarget(ir, Arch::Aarch64).unwrap();
        assert!(o.contains("@__rjar_v_my( ptr %0, ptr %rjar.va) {\n  %rjar.buf = alloca [6 x i64], align 16\n"), "{o}");
        assert!(o.contains("store ptr %rjar.va, ptr %2"), "{o}");
        assert!(o.contains("%rjar.x1 = sext i32 3 to i64"), "{o}");
        assert!(o.contains("%3 = call i32 (ptr, ptr) @__rjar_printf(ptr noundef %0, ptr %rjar.buf), !dbg !1"), "{o}");
    }

    #[test]
    fn unprototyped_call_becomes_plain() {
        assert_eq!(one("  %1 = call i32 (...) @f(i32 1)"), "  %1 = call i32 @f(i32 1)");
    }

    #[test]
    fn text_in_constants_is_untouched() {
        let ir = "declare i32 @foo(ptr, ...)\n@s = constant [9 x i8] c\"call void @llvm.va_start.p0(ptr %x) @foo( i32 (ptr, ...) @printf( asm \\22# x\\22\"\n@p = global ptr @foo";
        let o = retarget(ir, Arch::X86_64).unwrap();
        assert!(o.contains(ir.lines().nth(1).unwrap()), "{o}");
        assert!(o.contains("@p = global ptr @__rjar_v_foo"), "{o}");
    }
}
