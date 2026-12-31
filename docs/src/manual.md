# 手の道の間

「手の道の間」は、環境の受け持ちが、判じを host の file の仕組み（手の道）へ切り替えている間の状態。この間、resource-scheduler は割り当ても回も頼みも書かない。

| 操作 | 何をするか |
|---|---|
| `GET /manual`（`GetManual`） | 「手の道の間」か |
| `PUT /manual`（`SetManual`） | 「手の道の間」にする・外す（環境の受け持ち） |

形は [API の一覧](api-reference/index.html) にある。

## この間の動き

- 書く操作は、`SetManual` のほか全て 409 `ManualMode` で断る（割り当てを置く・消す、回を始める・心拍・終える、頼む・取り下げる、知らせを受け取る、線の値・範囲・自動を替える）。送り直しても通らない。
- 読む操作は応える。前の記録は、そのまま残る。
- 状態は DB に持つ。止めて起こし直しても、外すまで「手の道の間」のまま起きる（止まっていた server が、起きてから割り当てを出さない）。
- 切り替えと書き込みは入れ違わない: 書く操作は、書く接続を取った後に状態を確かめる（書く接続は 1 本）。`SetManual` が済んだ後に、書き込みは起きない。

## server を起こさずに替える

server が応えない時は、container を止めてから、同じ image の使い捨ての container で、volume の DB に副命令を打つ。

```sh
resource-scheduler-server manual on --by <名>
resource-scheduler-server manual off --by <名>
resource-scheduler-server manual show
```

- DB の path は、server と同じ `RESOURCE_SCHEDULER_DB`。
- 答え（JSON）を標準出力に出す。替えられなければ 1 で終わる。
- 同じ DB を開いた server が動いている間は、打たない（先に止める）。
