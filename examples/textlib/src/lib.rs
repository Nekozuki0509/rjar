//! .rjar ライブラリの例。中では普通に std や crates.io のクレートを使える。
use std::collections::BTreeMap;

rjar_api::wire! {
    #[derive(Debug, Clone, PartialEq)]
    pub struct Hit { pub start: usize, pub text: String }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Tree { Leaf(i64), Node(Vec<Tree>), Empty }
}

rjar_api::export! {
    /// 正規表現に一致した箇所をすべて返す
    pub fn search(pattern: &str, text: &str) -> Result<Vec<Hit>, String> {
        let re = regex::Regex::new(pattern).map_err(|e| e.to_string())?;
        Ok(re.find_iter(text).map(|m| Hit { start: m.start(), text: m.as_str().into() }).collect())
    }

    /// 単語の数をスレッドで分担して数える
    pub fn count(docs: Vec<String>) -> BTreeMap<String, u32> {
        let hs: Vec<_> = docs.into_iter().map(|d| std::thread::spawn(move || {
            let mut m = BTreeMap::new();
            for w in d.split_whitespace() { *m.entry(w.to_string()).or_insert(0) += 1 }
            m
        })).collect();
        let mut all = BTreeMap::new();
        for h in hs { for (k, v) in h.join().unwrap() { *all.entry(k).or_insert(0) += v } }
        all
    }

    pub fn total(t: Tree) -> i64 {
        match t { Tree::Leaf(n) => n, Tree::Node(v) => v.into_iter().map(total).sum(), Tree::Empty => 0 }
    }

    pub fn fail(why: &str) { panic!("ライブラリ内の失敗: {why}") }
}
