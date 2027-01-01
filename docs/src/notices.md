# 知らせ

環境の受け持ち（と、関わる Key のメンバー）に見てほしい出来事を「知らせ」と呼ぶ。知らせは DB に控え、受け取った物も歴史として残す。

| `kind` | いつ控えるか |
|---|---|
| `runOverCap` | 割り当てのいつまでを過ぎて流れていた回が、回の長さの上限を越えたので、その割り当てを空けた（[割り当て](permits.md)の「いつまでの意味」） |
| `askExpired` | 受け持ちの判じを待つ頼みを、`keeperWaitMinutes` が過ぎたので列から外した（[頼みの列](queue.md)の「列の順」） |
| `runUnknown` | 回の心拍が 180 秒届かず、流れているか分からなくなった（[見回り](patrol.md)の「心拍の切れた回」） |

- 控えるのは、書く操作（`PlacePermit`・`BeginRun`・`AskPermit`・`WithdrawAsk`）が判じる時と、15 秒ごとの[見回り](patrol.md)（`runUnknown` は見回りだけ）。同じ回・同じ頼みの知らせは、種類ごとに 1 度だけ控える。
- `GET /notices`（操作 `ListNotices`）は、まだ受け取っていない知らせを、関わる回・割り当て・頼みを添えて、古い順に返す。
- `POST /notices/{id}/take`（操作 `TakeNotice`）は、知らせを受け取った事にする。`ListNotices` に出なくなる。

`runOverCap` を受け取ったら、host でその回の process（`run.pid`）が残っていないかを確かめる。

`runUnknown` を受け取ったら、host でその回の process（`run.pid`）を確かめる。居なければ、回を終わった事にする（[回](runs.md)の「居ない回を片付ける」。操作 `ReportGone`）。

`askExpired` は、頼んだメンバー（`key`）と受け持ちに伝える。まだ要るなら、頼んだ側が新しい `id` で頼み直す。
