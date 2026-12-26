# rjar (実験版 0.2.1)

Rust のプログラムやライブラリを CPU 非依存の中間表現 (`.rjar`) にして配布し、動かす端末で機械語にする。

```
[開発機] cargo + rustc ──> LLVM ビットコード (std・C 依存込み、断片に分割) ──> app.rjar
[端末]   断片ごとに CPU 向けに書き換え ──> llc ──> リンク ──> キャッシュして実行
```

型検査・借用検査・単相化・主な最適化は開発機で終わる。端末に rustc / cargo / zig は要らない。

## インストール

### 共通: LLVM 22

```sh
sudo apt install llvm-22 lld-22
```

パッケージがなければ、LLVM 公式の apt リポジトリを追加してから、上のコマンドをもう一度実行する。

```sh
wget https://apt.llvm.org/llvm.sh
sudo bash llvm.sh 22
```

`/usr/lib/llvm-22/bin` は自動で探す。別の場所に入れた場合だけ `RJAR_LLVM` で指定する。

### 開発機 (Rust 1.97.0、LLVM 22.1、zig 0.17.1 で確認)

```sh
rustup toolchain install 1.97.0 --component rust-src
export RUSTUP_TOOLCHAIN=1.97.0

# zig: C のコンパイルと、実行機用の部品作りに使う
sudo apt install python3-venv
python3 -m venv ~/.local/share/ziglang-venv
~/.local/share/ziglang-venv/bin/pip install ziglang==0.17.1
mkdir -p ~/.local/bin
ln -sf "$(~/.local/share/ziglang-venv/bin/python -c 'import ziglang,os;print(os.path.join(os.path.dirname(ziglang.__file__),"zig"))')" ~/.local/bin/zig
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"

git clone https://github.com/Nekozuki0509/rjar
cd rjar
cargo install --path .
```

### 実行機 (64bit Linux、x86_64 / aarch64)

Rust も zig も要らない。`rjar` 本体と部品ファイルを開発機で作って渡す。

```sh
# 開発機 (rjar のディレクトリで)。x86_64 の実行機なら aarch64 を x86_64 に替える
rjar build -p rjar
rjar native --target aarch64 -o rjar-aarch64 rjar.rjar
rjar runtime --target aarch64 -o rt.zip
scp rjar-aarch64 rt.zip ユーザー名@実行機:

# 実行機
sudo install -m 755 rjar-aarch64 /usr/local/bin/rjar
rjar runtime --install rt.zip
```

`rt.zip` は `rjar` の版ごとに作り直す。

## プログラム

```sh
rjar build -C examples/fullstd    # 開発機: fullstd.rjar
rjar run fullstd.rjar             # 端末: 初回だけ変換、以後はキャッシュ
RJAR_JOBS=1 rjar run -O0 app.rjar # メモリと変換時間を最も抑える (実行は遅くなる)
```

## ライブラリ

作る側 (`examples/textlib`):

```rust
rjar_api::wire! { pub struct Hit { pub start: usize, pub text: String } }
rjar_api::export! {
    pub fn search(pattern: &str, text: &str) -> Result<Vec<Hit>, String> { /* 普通の Rust */ }
}
```

```sh
rjar build -C examples/textlib --lib   # textlib.rjar
rjar bindings textlib.rjar             # 使う側に貼る宣言を表示
```

使う側 (`examples/host`。普通の `cargo build` のアプリでも `.rjar` アプリでもよい):

```rust
let lib = Textlib::load("textlib.rjar")?;
lib.search(r"\d+", "a12 b345")
```

- 使う側から `rjar` コマンドが見える必要がある (PATH か `RJAR_BIN`)
- 関数の有無と型は `load` で照合し、違えば `Err` になる
- ライブラリ内の panic は、呼び出し側の panic として届く
- 受け渡せる型: 数値、bool、char、文字列、`&[u8]`、Vec、Option、Result、タプル、HashMap、BTreeMap、
  `wire!` で定義した struct / enum (enum の値は3個まで)。引数と戻り値は毎回コピーされる
- ジェネリック関数、トレイト、クロージャ、参照の返却は公開できない
- 一度読み込んだライブラリは外せない
- 読み込んだライブラリはアプリと同じ権限で動く。信頼できるものだけを使う

## 実機での計測

Raspberry Pi (aarch64、4コア、メモリ 904MiB) で `examples/fullstd` (tokio、regex、rayon、serde_json を含む) を
初回実行した結果 (rjar 0.2.1、最適化あり、並列数4)。全項目が成功した。

| | 時間 |
|---|---|
| 変換と実行の合計 | 1分0秒 |
| CPU 時間の合計 (user) | 3分42秒 |

2回目以降はキャッシュから起動するため、変換は入らない。

## 仕組み

LLVM IR は本来 CPU ごとに違う。全員が同じ仮想ターゲット (64bit little-endian / 汎用 Linux ABI / musl。
実体は riscv64gc-unknown-linux-musl) 向けにコンパイルし、実 CPU との差を端末側で埋める。

| 差 | 対処 |
|---|---|
| データレイアウト、CPU 名、機能フラグ | `src/retarget.rs` で書き換え |
| 32bit 値の符号拡張の約束 (`signext`) | C との境界で印を外す |
| 可変長引数 (`printf`、`open` など) | 「引数を並べた領域へのポインタ」を渡す普通の関数に書き換える |
| `struct stat`、`O_DIRECTORY` 等、`epoll_event`、syscall 番号、丸めモード | `shim/shim.c` で変換 |
| panic の巻き戻しに使うレジスタ番号、`spin_loop` | std の2ファイルを変更し、シムに問い合わせる |
| SIMD | CPU が決まった後、端末側で自動ベクトル化 |

libc は通常 musl を静的リンクする。`dlopen` を使うアプリとライブラリだけ、端末の glibc (2.31 以上) に動的リンクする。

## 制限

- `asm!`、アセンブリファイル、C++、ビルド済みの機械語ライブラリは未対応 (`rjar build` でエラーになる)
- `core::arch` の SIMD 命令を直接使うコードは、汎用実装へのフォールバックがなければ動かない。
  ring などの暗号処理も汎用 C 実装になるため遅い
- C から CPU 依存のもの (`ucontext`、`ptrace`、x86_64 での `long double` 版 libc 関数など) は使えない。
  シグナルハンドラで `ucontext` の中身を読むコードは検出できない
- `target_arch` と `std::env::consts::ARCH` は常に `riscv64` に見える
- 32bit OS、Windows、macOS では実行できない。ライブラリの読み込みは glibc の Linux だけ
- rustc 内部の仕組み (`-Zbuild-std` など) に依存しており、Rust の版が変わると調整が要ることがある
- `.rjar` を作った側と端末の LLVM の版 (22) を合わせる必要がある

## 検証

```sh
cargo test                                  # 変換器の単体テスト
rjar build -C examples/fullstd && rjar run fullstd.rjar
rjar build -C examples/cvar && rjar run cvar.rjar      # C との呼び出し規約
rjar build -C <テストのあるクレート> --test NAME       # 任意の結合テストを .rjar にできる
```
