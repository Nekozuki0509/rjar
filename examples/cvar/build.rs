fn main() {
    cc::Build::new().file("src/v.c").compile("v");
    println!("cargo:rerun-if-changed=src/v.c");
}
