use std::ffi::{CStr, c_char, c_int, c_void};
unsafe extern "C" { fn c_test(out: *mut c_char, n: usize) -> c_int; }

#[unsafe(no_mangle)]
extern "C" fn rust_cb(f: extern "C" fn(*mut c_void, c_int) -> c_int, ctx: *mut c_void, c: i8, u: u16) -> c_int {
    assert_eq!((c, u), (-3, 65535));
    f(ctx, 9)
}

fn main() {
    let mut b = [0 as c_char; 64];
    let r = unsafe { c_test(b.as_mut_ptr(), b.len()) };
    assert_eq!(r, 0, "C 側の確認 {r} 番が失敗");
    println!("{}", unsafe { CStr::from_ptr(b.as_ptr()) }.to_str().unwrap());
}
