# 変えたこと

## 未公開

- 骨を置いた: workspace・純粋な計算の crate（`resource_scheduler_core`。今は測った値の新しさの読みだけ）・CI・docs の本・roster の設定。
- API の定義（Smithy。今は `GetHealth` だけ）と、そこから作る server の骨・OpenAPI を置き、server（守りの層・SQLite の表と 600 の file）を置いた。
- 計測（machine-metrics の Prometheus）を読む部品と、操作 `GetState`（`GET /state`。host の今の状態と、値が判じに使えるほど新しいか）を足した。
