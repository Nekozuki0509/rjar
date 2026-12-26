//! `.rjar` ライブラリの公開 (`export!`) と読み込み (`import!`)。
//!
//! Rust の ABI は安定していないので、引数と戻り値は独自のバイト列にして受け渡す。
//! そのため作る側と使う側で rustc の版が違ってもよい。関数の型は読み込み時に照合する。
use std::{
    collections::{BTreeMap, HashMap},
    ffi::{CStr, CString, c_char, c_int, c_void},
    hash::Hash,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Stdio},
};

/// 受け渡しできる型。自作の構造体は [`wire!`] で対応させる。
pub trait Wire<'a>: Sized {
    fn put(&self, out: &mut Vec<u8>);
    /// 壊れた入力では `None`
    fn get(input: &mut &'a [u8]) -> Option<Self>;
    /// 照合用の型の説明。`path` は再帰する型で止まるため
    fn describe(out: &mut String, path: &mut Vec<&'static str>);
}

fn take<'a>(r: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, b) = r.split_at_checked(n)?;
    *r = b;
    Some(a)
}

macro_rules! numbers {
    ($($t:ident)*) => {$(
        impl<'a> Wire<'a> for $t {
            fn put(&self, out: &mut Vec<u8>) { out.extend_from_slice(&self.to_le_bytes()) }
            fn get(r: &mut &'a [u8]) -> Option<Self> { Some(Self::from_le_bytes(take(r, size_of::<$t>())?.try_into().ok()?)) }
            fn describe(o: &mut String, _: &mut Vec<&'static str>) { o.push_str(stringify!($t)) }
        }
    )*};
}
numbers!(u8 i8 u16 i16 u32 i32 u64 i64 u128 i128 f32 f64);

macro_rules! via {
    ($($t:ty as $w:ty, $n:literal, |$s:ident| $to:expr, |$v:ident| $from:expr;)*) => {$(
        impl<'a> Wire<'a> for $t {
            fn put(&self, out: &mut Vec<u8>) { let $s = self; let w: $w = $to; w.put(out) }
            fn get(r: &mut &'a [u8]) -> Option<Self> { let $v = <$w>::get(r)?; $from }
            fn describe(o: &mut String, _: &mut Vec<&'static str>) { o.push_str($n) }
        }
    )*};
}
via! {
    usize as u64, "usize", |s| *s as u64, |v| v.try_into().ok();
    isize as i64, "isize", |s| *s as i64, |v| v.try_into().ok();
    bool as u8, "bool", |s| *s as u8, |v| (v < 2).then_some(v == 1);
    char as u32, "char", |s| *s as u32, |v| char::from_u32(v);
}

impl<'a> Wire<'a> for &'a [u8] {
    fn put(&self, out: &mut Vec<u8>) {
        self.len().put(out);
        out.extend_from_slice(self);
    }
    fn get(r: &mut &'a [u8]) -> Option<Self> {
        let n = usize::get(r)?;
        take(r, n)
    }
    fn describe(o: &mut String, _: &mut Vec<&'static str>) {
        o.push_str("[u8]");
    }
}
impl<'a> Wire<'a> for &'a str {
    fn put(&self, out: &mut Vec<u8>) {
        self.as_bytes().put(out);
    }
    fn get(r: &mut &'a [u8]) -> Option<Self> {
        std::str::from_utf8(<&[u8]>::get(r)?).ok()
    }
    fn describe(o: &mut String, _: &mut Vec<&'static str>) {
        o.push_str("str");
    }
}
impl<'a> Wire<'a> for String {
    fn put(&self, out: &mut Vec<u8>) {
        self.as_str().put(out);
    }
    fn get(r: &mut &'a [u8]) -> Option<Self> {
        <&str>::get(r).map(Into::into)
    }
    fn describe(o: &mut String, _: &mut Vec<&'static str>) {
        o.push_str("str");
    }
}
impl<'a, T: Wire<'a>> Wire<'a> for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.len().put(out);
        out.reserve(self.len() * size_of::<T>());
        self.iter().for_each(|x| x.put(out));
    }
    fn get(r: &mut &'a [u8]) -> Option<Self> {
        let n = usize::get(r)?;
        // 壊れた長さで巨大な確保をしないよう、残りの入力量を上限にする
        let mut v = Vec::with_capacity(n.min(r.len()));
        for _ in 0..n {
            v.push(T::get(r)?);
        }
        Some(v)
    }
    fn describe(o: &mut String, p: &mut Vec<&'static str>) {
        o.push('[');
        T::describe(o, p);
        o.push(']');
    }
}
impl<'a, T: Wire<'a>> Wire<'a> for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_some().put(out);
        self.iter().for_each(|x| x.put(out));
    }
    fn get(r: &mut &'a [u8]) -> Option<Self> {
        Some(if bool::get(r)? { Some(T::get(r)?) } else { None })
    }
    fn describe(o: &mut String, p: &mut Vec<&'static str>) {
        T::describe(o, p);
        o.push('?');
    }
}
impl<'a, T: Wire<'a>, E: Wire<'a>> Wire<'a> for Result<T, E> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_ok().put(out);
        match self {
            Ok(x) => x.put(out),
            Err(e) => e.put(out),
        }
    }
    fn get(r: &mut &'a [u8]) -> Option<Self> {
        Some(if bool::get(r)? { Ok(T::get(r)?) } else { Err(E::get(r)?) })
    }
    fn describe(o: &mut String, p: &mut Vec<&'static str>) {
        o.push('<');
        T::describe(o, p);
        o.push('|');
        E::describe(o, p);
        o.push('>');
    }
}
macro_rules! maps {
    ($($m:ident: $($b:path),*;)*) => {$(
        impl<'a, K: Wire<'a> $(+ $b)*, V: Wire<'a>> Wire<'a> for $m<K, V> {
            fn put(&self, out: &mut Vec<u8>) { self.len().put(out); for (k, v) in self { k.put(out); v.put(out) } }
            fn get(r: &mut &'a [u8]) -> Option<Self> { (0..usize::get(r)?).map(|_| Some((K::get(r)?, V::get(r)?))).collect() }
            fn describe(o: &mut String, p: &mut Vec<&'static str>) { o.push('{'); K::describe(o, p); o.push(':'); V::describe(o, p); o.push('}') }
        }
    )*};
}
maps! { HashMap: Eq, Hash; BTreeMap: Ord; }
macro_rules! tuples {
    ($(($($t:ident $i:tt),*))*) => {$(
        impl<'a, $($t: Wire<'a>),*> Wire<'a> for ($($t,)*) {
            fn put(&self, _out: &mut Vec<u8>) { $(self.$i.put(_out);)* }
            fn get(_r: &mut &'a [u8]) -> Option<Self> { Some(($($t::get(_r)?,)*)) }
            fn describe(o: &mut String, _p: &mut Vec<&'static str>) { o.push('('); $($t::describe(o, _p); o.push(',');)* o.push(')') }
        }
    )*};
}
tuples! { () (A 0) (A 0, B 1) (A 0, B 1, C 2) (A 0, B 1, C 2, D 3) (A 0, B 1, C 2, D 3, E 4) (A 0, B 1, C 2, D 3, E 4, F 5) }

/// 構造体や enum (フィールドのない列挙も可) を受け渡せるようにする。
#[macro_export]
macro_rules! wire {
    () => {};
    ($(#[$m:meta])* $v:vis struct $n:ident { $($(#[$fm:meta])* $fv:vis $f:ident : $t:ty),* $(,)? } $($rest:tt)*) => {
        $(#[$m])* $v struct $n { $($(#[$fm])* $fv $f: $t),* }
        impl<'a> $crate::Wire<'a> for $n {
            fn put(&self, _out: &mut Vec<u8>) { $($crate::Wire::put(&self.$f, _out);)* }
            fn get(_r: &mut &'a [u8]) -> Option<Self> { Some(Self { $($f: $crate::Wire::get(_r)?),* }) }
            fn describe(o: &mut String, p: &mut Vec<&'static str>) {
                o.push_str(stringify!($n));
                if p.contains(&stringify!($n)) { return }
                p.push(stringify!($n));
                o.push('{');
                $(o.push_str(concat!(stringify!($f), ":")); <$t as $crate::Wire>::describe(o, p); o.push(',');)*
                o.push('}');
                p.pop();
            }
        }
        $crate::__source!($n, concat!($("#[", stringify!($m), "] ",)* stringify!($v), " struct ", stringify!($n), " { ", $(stringify!($fv), " ", stringify!($f), ": ", stringify!($t), ", ",)* "}"));
        $crate::wire!($($rest)*);
    };
    ($(#[$m:meta])* $v:vis enum $n:ident { $($k:ident $(($($t:ty),+ $(,)?))?),* $(,)? } $($rest:tt)*) => {
        $(#[$m])* $v enum $n { $($k $(($($t),+))?),* }
        $crate::__enum!($n; $($k $(($($t),+))?),*);
        $crate::__source!($n, concat!($("#[", stringify!($m), "] ",)* stringify!($v), " enum ", stringify!($n), " { ", $(stringify!($k $(($($t),+))?), ", ",)* "}"));
        $crate::wire!($($rest)*);
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __enum {
    ($n:ident; $($k:ident $(($($t:ty),+))?),*) => {
        impl<'a> $crate::Wire<'a> for $n {
            fn put(&self, out: &mut Vec<u8>) { $($crate::__variant!(put self out $n $k $(($($t),+))?);)* }
            fn get(r: &mut &'a [u8]) -> Option<Self> {
                let tag = <&str as $crate::Wire>::get(r)?;
                $($crate::__variant!(get tag r $n $k $(($($t),+))?);)*
                None
            }
            fn describe(o: &mut String, p: &mut Vec<&'static str>) {
                o.push_str(stringify!($n));
                if p.contains(&stringify!($n)) { return }
                p.push(stringify!($n));
                o.push('{');
                $(o.push_str(stringify!($k)); $(<($($t,)+) as $crate::Wire>::describe(o, p);)? o.push('|');)*
                o.push('}');
                p.pop();
            }
        }
    };
}
#[doc(hidden)]
#[macro_export]
macro_rules! __variant {
    (put $s:ident $o:ident $n:ident $k:ident) => { if let $n::$k = $s { $crate::Wire::put(&stringify!($k), $o); } };
    (put $s:ident $o:ident $n:ident $k:ident ($a:ty)) => { if let $n::$k(a) = $s { $crate::Wire::put(&stringify!($k), $o); $crate::Wire::put(a, $o); } };
    (put $s:ident $o:ident $n:ident $k:ident ($a:ty, $b:ty)) => { if let $n::$k(a, b) = $s { $crate::Wire::put(&stringify!($k), $o); $crate::Wire::put(a, $o); $crate::Wire::put(b, $o); } };
    (put $s:ident $o:ident $n:ident $k:ident ($a:ty, $b:ty, $c:ty)) => { if let $n::$k(a, b, c) = $s { $crate::Wire::put(&stringify!($k), $o); $crate::Wire::put(a, $o); $crate::Wire::put(b, $o); $crate::Wire::put(c, $o); } };
    (get $tag:ident $r:ident $n:ident $k:ident) => { if $tag == stringify!($k) { return Some($n::$k); } };
    (get $tag:ident $r:ident $n:ident $k:ident ($($t:ty),+)) => { if $tag == stringify!($k) { return Some($n::$k($(<$t as $crate::Wire>::get($r)?),+)); } };
}

/// 定義の文字列を `.rjar` に残し、`rjar bindings` で取り出せるようにする。
#[doc(hidden)]
#[macro_export]
macro_rules! __source {
    ($n:ident, $s:expr) => {
        const _: () = {
            const S: &str = $s;
            #[unsafe(export_name = concat!("rjar_src_", stringify!($n)))]
            #[used]
            static SOURCE: [u8; S.len()] = $crate::to_array(S);
        };
    };
}
#[doc(hidden)]
pub const fn to_array<const N: usize>(s: &str) -> [u8; N] {
    let mut a = [0; N];
    let mut i = 0;
    while i < N {
        a[i] = s.as_bytes()[i];
        i += 1;
    }
    a
}

#[doc(hidden)]
#[repr(C)]
pub struct Out {
    ptr: *mut u8,
    len: usize,
    cap: usize,
    free: Option<unsafe extern "C" fn(*mut u8, usize, usize)>,
}
unsafe extern "C" fn free(p: *mut u8, len: usize, cap: usize) {
    // SAFETY: Out を作った側 (同じアロケータを持つ側) の関数だけがここに届く
    drop(unsafe { Vec::from_raw_parts(p, len, cap) });
}

/// 公開関数の共通の入口。panic は境界を越えさせず、文字列にして返す。
#[doc(hidden)]
pub unsafe fn enter(args: *const u8, len: usize, out: *mut Out, f: impl FnOnce(&[u8]) -> Vec<u8>) -> c_int {
    // SAFETY: 呼び出し側 (Lib::call) が有効な領域を渡す
    let input = if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(args, len) } };
    let (code, v) = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(input))) {
        Ok(v) => (0, v),
        Err(e) => {
            let m = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()));
            (1, m.unwrap_or_else(|| "panic".into()).into_bytes())
        }
    };
    let mut v = std::mem::ManuallyDrop::new(v);
    // SAFETY: out は呼び出し側が用意した有効な領域
    unsafe { *out = Out { ptr: v.as_mut_ptr(), len: v.len(), cap: v.capacity(), free: Some(free) } };
    code
}

/// 関数をライブラリの公開 API にする。中身は普通の Rust。
#[macro_export]
macro_rules! export {
    ($($(#[$m:meta])* $v:vis fn $n:ident($($a:ident : $t:ty),* $(,)?) $(-> $r:ty)? $body:block)*) => {$(
        $(#[$m])* $v fn $n($($a: $t),*) $(-> $r)? $body
        const _: () = {
            #[unsafe(export_name = concat!("rjar_fn_", stringify!($n)))]
            unsafe extern "C" fn call(args: *const u8, len: usize, out: *mut $crate::Out) -> ::std::ffi::c_int {
                unsafe { $crate::enter(args, len, out, |mut _r| {
                    $(let $a: $t = $crate::Wire::get(&mut _r).expect("引数を復元できません");)*
                    let mut o = Vec::new();
                    $crate::Wire::put(&$n($($a),*), &mut o);
                    o
                }) }
            }
            #[unsafe(export_name = concat!("rjar_sig_", stringify!($n)))]
            unsafe extern "C" fn sig(_: *const u8, _: usize, out: *mut $crate::Out) -> ::std::ffi::c_int {
                unsafe { $crate::enter(::std::ptr::null(), 0, out, |_| $crate::signature!(($($t),*) $(-> $r)?).into_bytes()) }
            }
        };
        $crate::__source!($n, concat!("fn ", stringify!($n), "(", $(stringify!($a), ": ", stringify!($t), ", ",)* ")" $(, " -> ", stringify!($r))?));
    )*};
}

#[doc(hidden)]
#[macro_export]
macro_rules! signature {
    (($($t:ty),*) $(-> $r:ty)?) => {{
        let mut s = String::new();
        let p = &mut Vec::new();
        $(<$t as $crate::Wire>::describe(&mut s, p); s.push(',');)*
        s.push_str("->");
        <$crate::signature!(@ret $($r)?) as $crate::Wire>::describe(&mut s, p);
        s
    }};
    (@ret) => { () };
    (@ret $r:ty) => { $r };
}

/// 読み込む側で API を宣言する。`rjar bindings LIB.rjar` の出力を貼ればよい。
#[macro_export]
macro_rules! import {
    ($(#[$m:meta])* $v:vis struct $s:ident { $($(#[$fm:meta])* fn $n:ident($($a:ident : $t:ty),* $(,)?) $(-> $r:ty)?;)* }) => {
        $(#[$m])* $v struct $s { $($n: $crate::Func,)* }
        impl $s {
            /// `.rjar` を読み込む。初回はこの端末向けの変換が入る。関数がない、型が違う場合は `Err`。
            $v fn load(path: impl AsRef<::std::path::Path>) -> Result<Self, $crate::LoadError> {
                let lib = $crate::Lib::open(path.as_ref())?;
                Ok(Self { $($n: lib.func(stringify!($n), &$crate::signature!(($($t),*) $(-> $r)?))?,)* })
            }
            $($(#[$fm])* $v fn $n(&self, $($a: $t),*) $(-> $r)? {
                let mut _b = Vec::new();
                $($crate::Wire::put(&$a, &mut _b);)*
                self.$n.call(&_b)
            })*
        }
    };
}

#[derive(Debug)]
pub struct LoadError(String);
impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for LoadError {}

unsafe extern "C" {
    fn dlopen(p: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(h: *mut c_void, n: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

type Raw = unsafe extern "C" fn(*const u8, usize, *mut Out) -> c_int;

/// 読み込んだライブラリ。スレッドや TLS が残りうるので、閉じる操作は用意しない。
pub struct Lib(*mut c_void, String);

#[derive(Clone, Copy)]
pub struct Func(Raw);

impl Lib {
    pub fn open(path: &Path) -> Result<Self, LoadError> {
        let so = if path.extension().is_some_and(|e| e == "so") {
            path.as_os_str().as_bytes().to_vec()
        } else {
            let bin = std::env::var_os("RJAR_BIN").unwrap_or_else(|| "rjar".into());
            let o = Command::new(&bin)
                .arg("prepare")
                .arg(path)
                .stderr(Stdio::inherit())
                .output()
                .map_err(|e| LoadError(format!("{bin:?} を起動できません (RJAR_BIN で場所を指定できます): {e}")))?;
            if !o.status.success() {
                return Err(LoadError(format!("{} を変換できません", path.display())));
            }
            o.stdout.trim_ascii_end().to_vec()
        };
        let c = CString::new(so).map_err(|_| LoadError("パスに NUL があります".into()))?;
        // SAFETY: c は NUL 終端。RTLD_NOW (2)
        let h = unsafe { dlopen(c.as_ptr(), 2) };
        if h.is_null() {
            // SAFETY: 直前の dlopen が失敗しているので文字列が返る
            let e = unsafe { dlerror() };
            let e = if e.is_null() { "不明なエラー".into() } else { unsafe { CStr::from_ptr(e) }.to_string_lossy() };
            return Err(LoadError(format!("{}: {e}", path.display())));
        }
        Ok(Self(h, path.display().to_string()))
    }

    fn sym(&self, name: &str) -> Option<Func> {
        let c = CString::new(name).ok()?;
        // SAFETY: rjar_fn_* / rjar_sig_* は export! が Raw 型で定義する
        let p = unsafe { dlsym(self.0, c.as_ptr()) };
        (!p.is_null()).then(|| Func(unsafe { std::mem::transmute::<*mut c_void, Raw>(p) }))
    }

    pub fn func(&self, name: &str, want: &str) -> Result<Func, LoadError> {
        let err = |m: String| LoadError(format!("{}: {m}", self.1));
        let missing = || err(format!("関数 {name} がありません"));
        let sig = self.sym(&format!("rjar_sig_{name}")).ok_or_else(missing)?.raw(&[]).map_err(&err)?;
        if sig != want.as_bytes() {
            return Err(err(format!("関数 {name} の型が違います\n  ライブラリ: {}\n  読み込む側: {want}", String::from_utf8_lossy(&sig))));
        }
        self.sym(&format!("rjar_fn_{name}")).ok_or_else(missing)
    }
}

impl Func {
    fn raw(&self, args: &[u8]) -> Result<Vec<u8>, String> {
        let mut o = Out { ptr: std::ptr::null_mut(), len: 0, cap: 0, free: None };
        // SAFETY: args と o は呼び出しの間有効
        let code = unsafe { (self.0)(args.as_ptr(), args.len(), &mut o) };
        let v = if o.len == 0 { vec![] } else { unsafe { std::slice::from_raw_parts(o.ptr, o.len) }.to_vec() };
        if let Some(f) = o.free {
            // SAFETY: 確保した側の解放関数に、受け取った値をそのまま返す
            unsafe { f(o.ptr, o.len, o.cap) };
        }
        if code == 0 { Ok(v) } else { Err(String::from_utf8_lossy(&v).into_owned()) }
    }

    /// ライブラリ側で panic した場合は、呼び出し側の panic として伝える。
    #[track_caller]
    pub fn call<R: for<'a> Wire<'a>>(&self, args: &[u8]) -> R {
        match self.raw(args) {
            Ok(v) => R::get(&mut &v[..]).expect("戻り値を復元できません"),
            Err(m) => panic!("{m}"),
        }
    }
}
