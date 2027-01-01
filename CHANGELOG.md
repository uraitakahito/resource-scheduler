# 変えたこと

## 未公開

## 0.6.0

- 名指しの割り当て（`PlacePermit` の `pair`）を足した。環境の受け持ちが「重なる間の回は軽い形で流す」条件で名指した割り当てで、軽い割り当てか別の名指しの割り当て 1 つと重ねてよい（合わせて 2 つまで）。名指しの無い割り当ては今までどおり何とも重ねない。
- 名指しの割り当ての回: 重なる間は軽い形の回だけ（`BeginRun` の `lightRead` と `lightProblem`。外れたら断りの訳 `pairShape`）、回の上限は線の組の `pairRunMinutes`（既定 10 分）。重ならない時の軽い形の外の回は、後から重なる相手の始まりまでに上限を切る（1 分に満たなければ `pairSoon`）。上限は回の `cap` に残す。
- 相手の名指しの割り当てで軽い形の外の回が流れていて、その上限の終わりが始まりより後なら、重ねて置かない（`PlacePermit` の結果 `running`）。
- 重なる間の load の止め（`BeatRun` の `stop`）を、名指しの割り当ての回にも当てる（後から始まった側だけ）。
- 回に `shaped`（軽い形で流した回）・`cap`（始める時に決めた上限）・`loadMax`（始まりと心拍で読んだ 1 分の load の最大）を足した。
- 線の組（`Lines`）に `pairRunMinutes` を足した。必須でない欄で、無ければ 10 と読む（0.5.0 の呼ぶ側の組もそのまま受ける。覚えた組に欄が無い間は 10 と照らす）。
- DB の移し `0009_pair.sql`（割り当ての `pair`・回の `shaped`・`cap_secs`・`load_max`。足すだけ）。**この移しを当てた DB は 0.5.0 では開けない**（sqlx の Migrator の既定）。入れ替えの前に DB の控えを取り、戻す時は名指しの割り当てを置くのを止め、効いている名指しの割り当てが無くなってから、0.5.0 の image と控えの DB に戻す（控えから後の割り当て・回・知らせの記録は失われる）。
- API は足しだけ（欄と enum の値を足した）。0.5.0 の client からそのまま呼べる（名指しを使わなければ判じは替わらない）。

## 0.5.0

- 割り当ての種に `shot`（撮り。Chrome の写し）を足した。撮りだけの軽い割り当て（`light` と種 `shot`）を置ける。撮りの回は今までどおり割り当ての回数（`runs`・`per30`）に数えない。
- 撮り（`shot`）の軽い割り当てと `playwright` の軽い割り当ては重ねない（どちらも Chrome を起こし、GPU は load に出ないため）。
- 自動の範囲（`PutScope` の `kinds`）にも `shot` を書ける（初めの値は替えない）。
- API は足しだけ（種の enum に値を 1 つ足した）。0.4.0 の client からそのまま呼べる。DB の移行は無い。
- `BeginRun` の種（`kind`）に `shot` は書けない（400。撮りは `BeginShot`）。
- 0.4.0 に戻す時は、効いている（消していない・空ける時刻が過ぎていない）`shot` の割り当てが無くなってから戻す（0.4.0 は知らない種の字を落として読むので、効いている `shot` の軽い割り当ては種を絞らない軽い割り当てに読まれる）。範囲（`PutScope`）の `kinds` に `shot` が在れば、先に外してから戻す（0.4.0 は知らない種の字が 1 つでもあると範囲の全てを読めず、頼みの列の操作が誤りになる）。待っている頼みの `kinds` の `shot` は、0.4.0 では落ちて範囲の外（`kind`）として受け持ちの判じに回る。

## 0.4.0

- host が「居ない」と確かめた回を、回を始めずに片付ける操作を足した（`ReportGone`。`POST /runs/gone`。片付け方は `BeginRun` の `gone` と同じ）。
- API は足しだけで、0.3.1 の client からそのまま呼べる。DB の移行は無い。

## 0.3.1

- 割り当てを空けない時刻（`heldUntil`）は、いつまでが過ぎてから付ける。いつまでの前は、内の回が流れていても、いつまでで空くと読む（回が流れているだけで、いつまでの直後に続けて置く割り当てを断らない）。
- 組み終えて自分の binary を流しているだけの `cargo run`（心拍の `idle`）は、割り当てを空けない訳にも、上限を越えた知らせにも数えない。
- API の形・DB の移行は変えていない。

## 0.3.0

- 撮り（共有の口を開く Chrome）を始めてよいかを判じて記す操作を足した（`BeginShot`。`POST /shots`。種の字は `shot`。心拍と終わりは `BeatRun`・`EndRun`）。
- `BeginRun`・`BeginShot` は、始めない時も、判じに使った自分の割り当てを `permit` に返す。
- `EndRun` に、回が終わった時刻（`ended`）を足した（終わりを遅れて送る時に添える）。
- `ImportRecords` は、「手の道の間」でなくても、素で打つ印の割り当てで守りが通した回（`mode` が `raw`）だけの呼びを受ける（push の確かめの回と同じ）。

## 0.2.0

- 手の道の頼みと答えの記録を、判じないで入れる操作を足した（`ImportHandAsks`。`POST /records/asks`。割り当ての判じには使わない）。
- 消した割り当て・終わった回も含めて、時刻の間で読む操作を足した（`ListHistory`。`GET /records/history`）。
- 入れてある手の道の頼みに、自動の判じを流し直す操作を足した（`ReplayHandAsks`。`POST /records/asks/replay`。何も書かない）。
- DB を開く時の初めの接続は、時間切れになっても 30 秒まで張り直す（混んだ環境で、応える時の待ちの長さ（2〜3 秒）で切れて起きられない事があった）。

## 0.1.0

初めの版。

- 骨を置いた: workspace・純粋な計算の crate（`resource_scheduler_core`。今は測った値の新しさの読みだけ）・CI・docs の本・roster の設定。
- API の定義（Smithy。今は `GetHealth` だけ）と、そこから作る server の骨・OpenAPI を置き、server（守りの層・SQLite の表と 600 の file）を置いた。
- 計測（machine-metrics の Prometheus）を読む部品と、操作 `GetState`（`GET /state`。host の今の状態と、値が判じに使えるほど新しいか）を足した。
- 線の値の組を覚える操作（`GetLines`・`PutLines`）と、割り当てを置く・読む・消す操作（`PlacePermit`・`ListPermits`・`RemovePermit`）を足した。置く時の重なりの判じと書き込みは、1 つの transaction でする。書く操作の 503 は「書けたか分からない」と答える（送り直す前に読んで確かめる）。
- 回（命令 1 度の流し）を始めてよいかを判じて記す操作（`BeginRun`）と、心拍（`BeatRun`）・終わり（`EndRun`）・流れている回の読み（`ListRuns`）を足した。判じと始まりの書き込みは、1 つの transaction でする。
- 割り当てのいつまでを「新しく回を始めるのを止める時刻」にした: 流れている回が在る間は、いつまでを過ぎても空けない（`heldUntil`）。回が長さの上限（軽い回 5 分・Blender 10 分・ほか 60 分）を越えたら空けて、知らせ（`ListNotices`・`TakeNotice`）を控える。線の値に `blenderRunSeconds` を足した。
- 頼みの列を足した: 割り当てを頼む・聞き直す（`AskPermit`）・取り下げる（`WithdrawAsk`）・列を読む（`ListAsks`）と、自動で割り当ててよい範囲（`GetScope`・`PutScope`）・自動を止める／戻す（`SetAuto`）。範囲の内の頼みには、列の頭で、計測の値が新しく load が低く、重なる割り当てが無い時に、同じ transaction で軽い割り当てを置く。自動は、初めは止めてある。`PlacePermit` に `askId` を足した。
- 頼みの列: 環境の受け持ちの判じを待つ頼みは、列を止めない（列の頭の数えに入れない）。`keeperWaitMinutes` の初めの値を 30 分にし、長さで外した時は知らせ `askExpired` を控える（`Notice.ask`）。`PlacePermit` の `askId` で名指した頼みは長さで外さず、待っていない頼みを名指したら 400。
- image（空の image に binary 1 つと許しの文。arm64）と release の仕組み（tag で確かめてから ghcr.io に置く）・出した移行を替えていないかの確かめ・本の「動かす」「release を出す」「API」のページを足した。
- 見回りを足した: 15 秒ごとに、回の長さの上限・頼みの列の片付けを進め、心拍が 180 秒届かない回に「分からない」の印（`Run.unknown`）を付けて知らせ `runUnknown` を控える。見回りの心拍を healthz に出し（`patrolled`）、60 秒より古い間は `status` を `patrolStale` にして、自動では割り当てない（`hold` が `patrolStale`）。
- 記録をまとめて出す・判じないで入れる操作を足した（`ExportRecords`・`ImportRecords`。入れるのは「手の道の間」だけ。push の確かめの回はいつでも）。副命令 `export`・`import <file>`。`Run` に `permitFrom` を足した。
- 「手の道の間」を足した（`GetManual`・`SetManual`）: この間、書く操作は 409 `ManualMode` で断る。server を起こさずに DB の状態を替える副命令 `resource-scheduler-server manual on|off|show` を足した。
