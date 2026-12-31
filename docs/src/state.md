# 今の状態

`GET /state`（操作 `GetState`）は、host の今の状態と、その値が判じに使えるほど新しいかを返す。値は、計測のサービス machine-metrics の Prometheus から読む。

## 読む値

| 値 | 中身 | 新しさを見る出どころ |
|---|---|---|
| `load1` | 1 分の load average | `host` |
| `cores`・`usedCores` | コアの数と、使っているコアの数（1 分の平均） | `host` |
| `memoryPressure` | memory pressure の段（1 分の内の最大） | `pressure` |
| `containers` | container の名ごとの、使っているコアの数（多い順に 10 まで） | `container` |
| `processes` | process の名ごとの、使っているコアの数（多い順に 10 まで） | `process` |

## 新しさ

出どころは 4 つあり、`sources` に 1 つずつ出る。

- `host`: host の値の標本が取れた時刻。
- `container`・`pressure`・`process`: machine-metrics が値を取る部ごとの、最後に取れた時刻。

| `status` | 意味 |
|---|---|
| `fresh` | 取れてから 90 秒以内。使える |
| `stale` | 90 秒を越えた |
| `future` | 取れた時刻が今より 5 秒を越えて先（時計のずれ） |
| `missing` | 取れていない |

- `usable` は、4 つが全て `fresh` の時だけ true。false の間、resource-scheduler は割り当てを自動で出さない。
- 秒の小数は古い側に倒す（今は切り上げ、取れた時刻は切り捨てる）。
- 古い出どころの値も答えには出す。使うかは `usable` と `sources` で決める。

## 計測に聞けない時

計測に聞けない時も、`GET /state` は 200 で返す。`usable` は false で、`metricsError` に訳の鍵が入る。

| `metricsError` | 訳 |
|---|---|
| `unreachable` | つなげない |
| `timeout` | 4 秒の内に答えが揃わない |
| `returned` | 200 でない答え |
| `unreadable` | 答えを読めない |

## 計測への聞き方

- 聞く先は、環境変数 `RESOURCE_SCHEDULER_METRICS`（既定 `http://machine-metrics.box:9090`）。
- 使う道は `GET /api/v1/query` だけ。書く道は叩かない。
- 送る問い（PromQL）は、`crates/core/src/asks.rs` の表の定数だけ。呼びの引数から組まない。
- 全ての問いを並べて送り、合わせて 4 秒まで待つ。送り直さない。
