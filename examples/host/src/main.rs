//! .rjar ライブラリを読み込む側の例。
//! 下の wire! と import! は `rjar bindings textlib.rjar` の出力をそのまま貼ったもの。
use std::collections::BTreeMap;

rjar_api::wire! {
    #[derive(Debug, Clone, PartialEq)] pub enum Tree { Leaf(i64), Node(Vec<Tree>), Empty }
    #[derive(Debug, Clone, PartialEq)] pub struct Hit { pub start: usize, pub text: String, }
}

rjar_api::import! {
    pub struct Textlib {
        fn search(pattern: &str, text: &str, ) -> Result<Vec<Hit>, String>;
        fn total(t: Tree, ) -> i64;
        fn fail(why: &str, );
        fn count(docs: Vec<String>, ) -> BTreeMap<String, u32>;
    }
}

rjar_api::import! { struct Wrong { fn total(t: String) -> i64; } }
rjar_api::import! { struct Missing { fn nothing(); } }

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("使い方: host textlib.rjar")?;
    let lib = Textlib::load(&path)?;
    println!("{:?}", lib.search(r"\d+", "a12 b345"));
    println!("{:?}", lib.search("(", "").unwrap_err().lines().last());
    println!("{:?}", lib.count(vec!["x y x".into(), "y z 日本".into()]));
    println!("{}", lib.total(Tree::Node(vec![Tree::Leaf(40), Tree::Empty, Tree::Node(vec![Tree::Leaf(2)])])));
    std::panic::set_hook(Box::new(|_| {}));
    let e = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lib.fail("わざと"))).unwrap_err();
    println!("捕まえた panic: {}", e.downcast_ref::<String>().unwrap());
    println!("{}", Wrong::load(&path).err().unwrap());
    println!("{}", Missing::load(&path).err().unwrap());
    let t = std::time::Instant::now();
    for _ in 0..100_000 { std::hint::black_box(lib.total(Tree::Leaf(1))); }
    eprintln!("1回の呼び出し: {} ns", t.elapsed().as_nanos() / 100_000);
    Ok(())
}
