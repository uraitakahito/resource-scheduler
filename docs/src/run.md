# 動かす

resource-scheduler は、公開済みの image を container ランタイムで起動して使う。ランタイムは、OCI の image を動かせる物ならよい（Apple Container・Docker・Podman など。下の「container ランタイム」）。host（resource-scheduler を動かす環境）の `127.0.0.1` だけに出し、LAN にもインターネットにも開かない。記録（割り当て・回・頼み・知らせ）は、container の volume の DB にだけ置く。

> [!WARNING]
> resource-scheduler の container を起こす・止める・バージョンを上げる・消すのと、data の volume（`resource-scheduler-data-v1`）に触るのは、**環境の受け持ちだけ**がする。
>
> 止めている間、呼ぶ側（roster）は、CPU 負荷の高い命令を新しく始めない（もう流れている命令は止めない。push の前の確かめだけは流れる）。止まりが長くなる時は、先に[「手の道の間」](manual.md)へ切り替える。volume を消すと、記録が戻らない（戻せるのは控えからだけ）。

| 物 | 値 |
|---|---|
| image | `ghcr.io/uraitakahito/resource-scheduler:v<version>`（[release](https://github.com/uraitakahito/resource-scheduler/releases) に digest がある。arm64 だけなので、arm64 の host で動かす） |
| container | `resource-scheduler.box`（`127.0.0.1:8812` → 中の 8080。メモリは 200 MiB（Apple Container で付けられる下限）、CPU は 1） |
| URL | host からは `http://127.0.0.1:8812/`（道は [API の一覧](api-reference/index.html)） |
| DB | 名前つきの volume `resource-scheduler-data-v1`（中の `/data/resource-scheduler.db`。file は 600）。host の folder は mount しない |
| 設定 | 環境変数 `RESOURCE_SCHEDULER_DB`（既定 `/data/resource-scheduler.db`）・`RESOURCE_SCHEDULER_LISTEN`（既定 `0.0.0.0:8080`）・`RESOURCE_SCHEDULER_METRICS`（計測の Prometheus の URL。既定 `http://machine-metrics.box:9090`）。既定のままでよい |
| 外へのつながり | 計測（machine-metrics の Prometheus）を読むだけ（同じ network の container。書かない）。インターネットへは出ない |

## container ランタイム

このページの命令は、Apple Container の `container` で書く。Docker と Podman では、頭の `container` を `docker`・`podman` に替えて打つ。替えるだけでは通らないのは、次の 2 つ:

- `container list`: Docker・Podman では、`docker ps`・`podman ps`。
- `container system …`: Apple Container だけの命令。Docker・Podman では打たない。

## container の名前と DNS

名前は `resource-scheduler.box`。計測の container（`machine-metrics.box`）と同じ network に置き、名前で引く。IP アドレスは起こし直すと替わりうるので、IP アドレスでは書かない。名前で引くための用意は、container ランタイムによって違う:

- **Apple Container**: 名前の `.` の後ろ（`box`）を DNS の domain として、同じ network（`default`）の container に名前で答える。domain `box` は、host に前からある物を使う（`container system dns list` に出る）。
- **Docker・Podman**: 名前で引けるのは、自分で作った network の中だけ。`docker network create <network>` で作り、resource-scheduler と計測の container の両方の `run` に `--network <network>` を足す。

計測に繋がらない間も、resource-scheduler は起きて応える。今の状態（`GET /state`）は「判じに使えない」（`usable: false`）になり、頼みに自動では割り当てない（[今の状態](state.md)・[頼みの列](queue.md)）。

### 受ける要求

resource-scheduler が受けるのは、`Host` が `127.0.0.1`・`localhost` の要求だけ（ほかは 403）。browser で開いたほかのページが resource-scheduler を読む・書く（DNS rebinding など）のを断るため。`Origin` の付いた書く要求（`GET`・`HEAD` のほか）も 403。host の外（LAN・インターネット）からは、`-p 127.0.0.1:…` で出すので、そもそも届かない。

## 初めて起こす

```sh
container system dns list                    # Apple Container だけ。domain box が出るか
container image pull ghcr.io/uraitakahito/resource-scheduler:v0.3.0
container image inspect ghcr.io/uraitakahito/resource-scheduler:v0.3.0 | grep -o 'sha256:[0-9a-f]*'   # release の digest がこの中にあるか
container volume create resource-scheduler-data-v1
container run -d --name resource-scheduler.box -p 127.0.0.1:8812:8080 -v resource-scheduler-data-v1:/data -m 200M --cpus 1 ghcr.io/uraitakahito/resource-scheduler:v0.3.0
```

- digest の見方: `container image inspect` の行が出す値のどれかが、release の digest と同じならよい。Apple Container の `container image list` に出る digest は、Apple Container が付ける別の値なので、比べるのに使わない。
- `container volume create` は初めての時だけ。2 度目からは、volume はもうある。
- 起きる時に、まだ当てていない移行の SQL（`crates/server/migrations/`）を DB に当てる。DB の file が無ければ 600 で作り、在れば 600 に直す。
- 新しい DB は、自動の割り当てを止めてあり（[頼みの列](queue.md)）、「手の道の間」ではない（[手の道の間](manual.md)）。

> [!WARNING]
> `-p` には必ず `127.0.0.1:` を書く。`-p 8812:8080` と書くと LAN に開く。

## 止める・起こし直す

```sh
container stop resource-scheduler.box
container start resource-scheduler.box
```

止める合図で、受けている要求を終えてから閉じる。起こし直した後の 30 秒は、回の心拍の欠けを数えない（[見回り](patrol.md)）。

## 確かめる

1. `container list` に `resource-scheduler.box` が `running` で出る。
2. `curl -s http://127.0.0.1:8812/healthz` が `{"status":"ok","version":"<version>","patrolled":"…","now":"…"}` を返す（`version` が起こしたバージョン。`patrolled` は最後に済んだ見回りで、15 秒ごとに進む。`status` が `patrolStale` なら、見回りが固まっている。[見回り](patrol.md)）。
3. `curl -s http://127.0.0.1:8812/state` の `usable` が `true`（計測を読めている。`false` なら、`sources` と `metricsError` で、どの値が古いか・欠けているかを見る）。
4. `lsof -nP -iTCP:8812 -sTCP:LISTEN` が `127.0.0.1:8812` だけを出す（`*:` で始まる行があれば LAN に開いている）。
5. `curl -s -o /dev/null -w '%{http_code}' -H 'Host: evil.example' http://127.0.0.1:8812/healthz` が `403`。

## server を起こさずに打つ

止めた container の volume の DB に、同じ image の使い捨ての container で副命令を打てる（[手の道の間](manual.md)・[記録をまとめて出す・入れる](records.md)）。同じ DB を開いた server が動いている間は打たない。

```sh
container stop resource-scheduler.box
container run --rm -v resource-scheduler-data-v1:/data ghcr.io/uraitakahito/resource-scheduler:v<version> manual show
container run --rm -v resource-scheduler-data-v1:/data ghcr.io/uraitakahito/resource-scheduler:v<version> manual on --by <名>
container run --rm -v resource-scheduler-data-v1:/data ghcr.io/uraitakahito/resource-scheduler:v<version> export
```

volume を付け忘れると（DB の file が無いと）、DB を作らずに 1 で終わる。

## バージョンを上げる

1. [CHANGELOG.md](https://github.com/uraitakahito/resource-scheduler/blob/main/CHANGELOG.md) で、API と移行の SQL が変わるかを見る（移行が足されたバージョンは、当てた後に前のバージョンへ戻せない。sqlx が知らない移行を見て、起きずに落ちる）。
2. 新しいバージョンの image を pull し、digest を release の値と見比べる（「初めて起こす」の `container image pull` と `container image inspect` の行のバージョンを替えて打つ）。
3. 止めて、「控えを取る」をし、container を消して、新しいバージョンで起こす。volume はそのまま付くので、記録は残る。

   ```sh
   container stop resource-scheduler.box
   # ここで「控えを取る」
   container rm resource-scheduler.box
   container run -d --name resource-scheduler.box -p 127.0.0.1:8812:8080 -v resource-scheduler-data-v1:/data -m 200M --cpus 1 ghcr.io/uraitakahito/resource-scheduler:v<新しいバージョン>
   ```

4. 「確かめる」をする。駄目なら、`container stop resource-scheduler.box`・`container rm resource-scheduler.box` の後、前のバージョンで `container run` を打つ（移行が足されていなければ、同じ volume で起きる。足されていたら、3 の控えから戻す。「控えから戻す」）。
5. 古い image は `container image rm` で消す。

止めてから起きるまでの間（十数秒から数分）、呼ぶ側は CPU 負荷の高い命令を新しく始めない。

## 控えを取る

**バージョンを上げる前と、volume に触る前**に取る。resource-scheduler を止めてから、volume の DB の file を写す（動かしたままでは取らない。書いている途中の file を写しうる）。

```sh
container stop resource-scheduler.box
mkdir -p -m 700 ~/resource-scheduler-backups
container run --rm \
  -v resource-scheduler-data-v1:/data:ro -v "$HOME/resource-scheduler-backups:/out" \
  public.ecr.aws/docker/library/rust:1.100.0-alpine@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 \
  sh -c 'umask 077 && cp /data/resource-scheduler.db "/out/resource-scheduler-$(date +%Y%m%d-%H%M).db"'
container start resource-scheduler.box
```

- 動かす image は空で `cp` も無いので、file を写す時だけ、shell のある image を借りる（上は `Containerfile` の build の段と同じ物を、同じ digest で名指している。tag だけで名指さない: この container は、記録の入った DB を読み、控えの folder に書ける）。
- 止める合図で閉じた DB は、書きかけ（`-wal`）を本体に入れ終えている。`/data` に `resource-scheduler.db-wal` が残っていたら（止める合図でなく落ちた後）、1 度起こして止め直してから写す。
- 置き場は `~/resource-scheduler-backups/`（本人だけが入れる 700）。file は本人だけが読める 600 にする（中身は、メンバーの名・命令の字・worktree の path）。
- 控えは、repo・CI・共有の folder に置かない。

## 控えから戻す

volume を失った・DB が壊れた時。

```sh
container stop resource-scheduler.box
container run --rm \
  -v resource-scheduler-data-v1:/data -v "$HOME/resource-scheduler-backups:/in:ro" \
  public.ecr.aws/docker/library/rust:1.100.0-alpine@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 \
  sh -c 'rm -f /data/resource-scheduler.db-wal /data/resource-scheduler.db-shm && cp /in/resource-scheduler-<日時>.db /data/resource-scheduler.db'
container start resource-scheduler.box
```

- 入れた file の形は、server が開く時に 600 に直す。
- 控えの後に書いた記録（割り当て・回）は戻らない。起こす前に「手の道の間」にして（「server を起こさずに打つ」）、今の割り当てと流れている回を host の側の記録と見比べてから外す（[手の道の間](manual.md)）。
- 控えが無ければ、空の volume で起こす（歴史は戻らない。今の割り当てと回は、[記録を入れる](records.md)で入れ直せる）。

## volume を消す

> [!CAUTION]
> `container volume rm resource-scheduler-data-v1` は、**割り当て・回・頼み・知らせの記録と、線の値・範囲・「手の道の間」の印の全てを消す**。戻せるのは、前に取った控えからだけ。
