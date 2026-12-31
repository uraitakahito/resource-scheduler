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

- `usable` は、次の 3 つが揃った時だけ true。false の間、resource-scheduler は割り当てを自動で出さない。
  - 4 つの出どころが全て `fresh`。
  - 計測への問いが全て答えられた（`metricsError` が無い）。
  - `load1`・`cores`・`usedCores`・`memoryPressure` が全て在る（時刻は新しくても、値の系列が空なら使わない）。
- `containers`・`processes` が空なのは、動いている物が無い時と区別できないので、`usable` には入れない。新しさは `sources` の `container`・`process` で見る。
- 同じ部の最後に取れた時刻が 2 つ以上届いたら、いちばん古い物で見る。
- 秒の小数は古い側に倒す（今は切り上げ、取れた時刻は切り捨てる）。
- 古い出どころの値も答えには出す。使うかは `usable` と `sources` で決める。

## 計測に聞けない時

計測に聞けない時も、`GET /state` は 200 で返す。問いが 1 つでも落ちれば `usable` は false で、`metricsError` に初めの訳の鍵が入る（読めた値は出す）。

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
