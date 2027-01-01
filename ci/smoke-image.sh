#!/usr/bin/env bash
# image が、空の image の中で起き、/healthz に答え、外の Host と browser からの書き込みと大きすぎる本文を断り、
# DB に書いて読み返せ、止める合図で自分から終わり、止めた volume の DB に副命令を打て、同じ volume で起こし直せるかを見る。
# 断る答えは restJson1 の形（X-Amzn-Errortype）。書くのは「手の道の間」の印だけ（作り物の名で）。
# 計測（machine-metrics）には繋がない: 今の状態（/state）は「判じに使えない」と答える。
# 使い方: ci/smoke-image.sh <image>
# container の名は smoke-resource-scheduler にする（共有の環境の守りの宣言（--name resource-scheduler.box・-v resource-scheduler-data* など）に
# 当てないため）。
# 手元で流す時は、名と port を SMOKE_NAME・SMOKE_PORT で替えられる（既定は smoke-resource-scheduler と 18882）。
# 前に出したバージョンの image が書いた volume を、この image で開けるか（移行を当てて、前の記録を読めるか）は、
# 初めのバージョン（0.1.0）を出した後に足す（今は、前のバージョンが無い）。
set -euo pipefail

usage='使い方: ci/smoke-image.sh <image>'
image=${1:?$usage}
if [ $# -ne 1 ]; then
  echo "$usage" >&2
  exit 2
fi
name=${SMOKE_NAME:-smoke-resource-scheduler}
port=${SMOKE_PORT:-18882}
url=http://127.0.0.1:$port
tmp=${RUNNER_TEMP:-/tmp}

up() {
  for _ in $(seq 1 40); do
    if curl -fsS "$url/healthz"; then return; fi
    sleep 0.5
  done
  return 1
}
# 後片付け: container と volume を消す（落ちた時は、消す前に log を出す）。
cleanup() {
  if docker inspect "$name" >/dev/null 2>&1; then docker logs "$name" || true; fi
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker volume rm "$name-data" >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker run -d --name "$name" -p "127.0.0.1:$port:8080" -v "$name-data:/data" "$image"
up | tee "$tmp/healthz.json"
jq -e '.status == "ok" and (.version | length > 0) and (.now | length > 0)' "$tmp/healthz.json" >/dev/null
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
# Host が 127.0.0.1・localhost でない要求は 403（container の名で来た物も。読む側は Host を付け替える）。
test "$(code -H 'Host: evil.example' "$url/healthz")" = 403
test "$(code -H 'Host: resource-scheduler.box:8080' "$url/healthz")" = 403
# browser の中のページからの書く要求（Origin の付いた POST）も 403。
test "$(code -X POST -H 'Origin: https://evil.example' "$url/healthz")" = 403
# 断る答えは、生成した層の誤りと同じ restJson1 の形（header に型の名・本文は JSON の message）。
for header in 'Host: evil.example' 'Origin: https://evil.example'; do
  curl -s -D "$tmp/forbidden-head.txt" -o "$tmp/forbidden.json" -X POST -H "$header" "$url/healthz"
  tr -d '\r' <"$tmp/forbidden-head.txt" | grep -qix 'x-amzn-errortype: forbidden'
  jq -e '.message | length > 0' "$tmp/forbidden.json" >/dev/null
done
# 本文は 4 MiB まで（越えれば 413 PayloadTooLarge）。
head -c $((4 * 1024 * 1024 + 1)) /dev/zero >"$tmp/large.bin"
test "$(code -X POST -H 'Content-Type: application/json' --data-binary "@$tmp/large.bin" "$url/healthz")" = 413
rm -f "$tmp/large.bin"
# 計測に繋がらない間は、今の状態を「判じに使えない」と答える（落ちない）。
curl -fsS "$url/state" >"$tmp/state.json"
jq -e '.usable == false' "$tmp/state.json" >/dev/null
# 見回りが回っている（起きてすぐの 1 回が済んでいる）。
curl -fsS "$url/healthz" >"$tmp/healthz.json"
jq -e '.status == "ok" and (.patrolled | length > 0)' "$tmp/healthz.json" >/dev/null
# DB に書いて読み返す: 「手の道の間」にする。その間、ほかの書く操作は 409 ManualMode。
curl -fsS -X PUT -H 'Content-Type: application/json' -d '{"on":true,"by":"smoke"}' "$url/manual" >"$tmp/manual.json"
jq -e '.manual == true and .was == false' "$tmp/manual.json" >/dev/null
curl -fsS "$url/manual" >"$tmp/manual.json"
jq -e '.manual == true' "$tmp/manual.json" >/dev/null
curl -s -D "$tmp/manual-head.txt" -o /dev/null -X POST -H 'Content-Type: application/json' -d '{"by":"smoke"}' "$url/notices/1/take"
tr -d '\r' <"$tmp/manual-head.txt" | grep -qix 'x-amzn-errortype: manualmode'
# 止める合図（SIGTERM）で、自分から終わるか（PID 1 は受け口が無いと合図を無視する）。
docker stop "$name"
test "$(docker inspect -f '{{.State.ExitCode}}' "$name")" = 0
# （grep -q に pipe でつながない: grep が先に終わると、書く側が SIGPIPE で落ち、pipefail で全体が落ちる）
logs=$(mktemp)
docker logs "$name" >"$logs" 2>&1
grep -q 'signal SIGTERM' "$logs"
grep -q 'resource-scheduler stopped' "$logs"
rm -f "$logs"
# 止めた volume の DB に、server を起こさずに副命令を打てる（同じ image の使い捨ての container で）。
docker run --rm -v "$name-data:/data" "$image" manual show >"$tmp/offline.json"
jq -e '.manual == true' "$tmp/offline.json" >/dev/null
docker run --rm -v "$name-data:/data" "$image" export >"$tmp/offline.json"
jq -e '.manual == true and .permits == [] and .runs == []' "$tmp/offline.json" >/dev/null
docker run --rm -v "$name-data:/data" "$image" manual off --by smoke >"$tmp/offline.json"
jq -e '.manual == false and .was == true' "$tmp/offline.json" >/dev/null
# DB の無い所（volume を付け忘れた時）では、DB を作らずに 1 で終わる。
if docker run --rm "$image" manual show >/dev/null 2>&1; then
  echo "DB が無いのに、副命令が通った" >&2
  exit 1
fi
# 起こし直しても、volume の DB を開ける（当てた移行をもう一度当てようとして落ちない）。副命令の書き込みが残っている。
docker start "$name"
up
curl -fsS "$url/manual" >"$tmp/manual.json"
jq -e '.manual == false' "$tmp/manual.json" >/dev/null
echo "image は動く: ${image}"
