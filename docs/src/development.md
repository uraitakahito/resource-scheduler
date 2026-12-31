# 開発

## 道具

- Rust は `rust-toolchain.toml` の版（rustup が入れる）。
- 本は mdBook（`mdbook build docs`）。

## 確かめ

| 確かめ | 命令 | どこで流すか |
|---|---|---|
| 書き方 | `cargo fmt --all --check` | push の前（roster push）と CI |
| lint | `cargo clippy --locked --all-targets -- -D warnings` | push の前と CI |
| 試験 | `cargo test --locked` | push の前と CI |
| 本 | `mdbook build docs` | push の前と CI |
| 弱点と license | `cargo deny --workspace check advisories licenses` | CI（PR ごとと週に 1 度） |

push の前に流す物は `.claude/roles/config.jsonc` の `push` の欄に書く。

## 試験と例のデータ

この repo は公開なので、試験・例・docs のデータ（メンバーの名・課題の Key・命令・path）には、作り物と分かる物だけを使う（`EXAMPLE-1`・`member-a`・`cargo test`）。本物の課題の Key や中身・会社の名・手元の path を書かない。CHANGELOG と commit に、この repo を作る roster の課題の Key（`AI-130`）を書くのは、作業の印で、データではない。

## crate

| crate | 中身 |
|---|---|
| `crates/core`（`resource_scheduler_core`） | 測った値が判じに使えるほど新しいかの読み。DB も網も持たない |

server と Smithy から作る骨は、次の PR で足す。

## 作る段

roster の課題 AI-130 の計画の段のうち、この repo の物。

| 段 | 中身 |
|---|---|
| 1 | 骨（workspace・CI・本・roster の設定）と、Smithy の定義・server の骨 |
| 2 | host の計測（Prometheus）を読む部品と、今の状態の操作 |
| 3 | DB と、記録の API（割り当て・回・頼み）と、判じ |
| 4 | 周期の見回り・image と release（0.1.0） |
| 5 | container を起こす（共通の DevOps） |
