# 開発

## 道具

- Rust は `rust-toolchain.toml` のバージョン（rustup が入れる）。
- 本は mdBook（`mdbook build docs`）。

## 確かめ

| 確かめ | 命令 | どこで流すか |
|---|---|---|
| 書き方 | `cargo fmt --all --check` | push の前（roster push）と CI |
| lint | `cargo clippy --locked --all-targets -- -D warnings` | push の前と CI |
| 試験 | `cargo test --locked` | push の前と CI |
| 本（ERROR・WARN の行が出たら落とす） | `ci/docs-build.sh` | push の前と CI |
| 出した移行の SQL を替えていないか | `ci/check-migrations.sh` | push の前と CI |
| 本の「動かす」のバージョンが `Cargo.toml` と同じか | `ci/check-docs-version.sh` | push の前と CI |
| 本の API のページの Redoc が固めたバージョンの物か | `ci/docs-redoc.sh --check` | push の前と CI |
| release の道具の試験 | `ci/test-*.sh` | push の前と CI |
| 本の API のページに操作が全て出るか（Chrome で開く） | `ci/docs-api-check.sh docs/book` | CI |
| image（中身の一覧・設定・秘密の走査・動くか） | `ci/check-image.sh`・`ci/smoke-image.sh` | CI（job `image`）と release |
| 骨の試験（定義の例から作った protocol の試験） | `cargo test --locked -p resource_scheduler_sdk` | CI |
| 定義と生成した物が合うか | `ci/gen.sh --check` | CI |
| 定義が出したバージョンから壊れていないか | `ci/gen.sh --diff` | CI |
| 弱点と license | `cargo deny --workspace check advisories licenses` | CI（PR ごとと週に 1 度） |

push の前に流す物は `.claude/roles/config.jsonc` の `push` の欄に書く。

## 試験と例のデータ

この repo は公開なので、試験・例・docs のデータ（メンバーの名・課題の Key・命令・path）には、作り物と分かる物だけを使う（`EXAMPLE-1`・`member-a`・`cargo test`）。本物の課題の Key や中身・会社の名・手元の path を書かない。CHANGELOG・commit・下の「作る段」に、この repo を作る roster の課題の Key（`AI-130`）を書くのは、作業の印で、データではない。

## crate

| crate | 中身 |
|---|---|
| `crates/core`（`resource_scheduler_core`） | 計測に送る問いの表・測った値が判じに使えるほど新しいかの読み・線の値の組・割り当てを置いてよいかの判じ・回を始めてよいかの判じ。DB も網も持たない |
| `crates/server`（`resource-scheduler`。binary `resource-scheduler-server`） | server。生成した骨に処理を入れ、守りの層（`Host`・`Origin`・本文の上限・時間切れ）を前に掛ける。DB は SQLite（`crates/server/migrations/`）で、file は 600 |
| `crates/resource-scheduler-sdk`（`resource_scheduler_sdk`） | Smithy の定義 `model/` から smithy-rs が作った server の骨。手で直さない |

## 定義と生成

API は `model/model/resource-scheduler.smithy` に Smithy で書く。定義を変えたら `ci/gen.sh` を流し、作り直した骨（`crates/resource-scheduler-sdk/`）と OpenAPI（`docs/src/api-reference/resource-scheduler.openapi.json`）を一緒に commit する。CI の `ci/gen.sh --check` が、入れてある物と定義が合うかを見る。

- 呼ぶ側（roster）の client は、roster の `cli/gen/gen.sh` が release の tag の定義から作る。
- 生成器（`model/smithy-build.json` の Maven の依存）を変えたら、`ci/gen.sh --lock` で `model/smithy-lock.json` を作り直して一緒に commit する。
- 要る物: curl・unzip・jq・shasum・rustfmt（Smithy の CLI は JRE を同梱しているので、Java は要らない）。

## 作る段

roster の課題 AI-130 の計画の段のうち、この repo の物。

| 段 | 中身 |
|---|---|
| 1 | 骨（workspace・CI・本・roster の設定）と、Smithy の定義・server の骨 |
| 2 | host の計測（Prometheus）を読む部品と、今の状態の操作 |
| 3 | DB と、記録の API（割り当て・回・頼み）と、判じ |
| 4 | 周期の見回り・image と release（0.1.0） |
| 5 | container を起こす（共通の DevOps） |
