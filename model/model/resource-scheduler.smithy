$version: "2"

// resource-scheduler の API の定義。server の骨（crates/resource-scheduler-sdk/）を、ここから ci/gen.sh で作る。
// 呼ぶ側（roster）の client は、roster の cli/gen/gen.sh が、release の tag のこの定義から作る。
// 回・頼みの操作は、後の PR で足す。
namespace dev.resourcescheduler

use aws.protocols#restJson1
use smithy.test#httpRequestTests
use smithy.test#httpResponseTests
use smithy.framework#ValidationException

/// CPU 負荷の高い命令に資源の割り当てを出す、手元のサーバー。
///
/// - URL は `http://127.0.0.1:8812/`。
/// - 受けるのは、`Host` が 127.0.0.1・localhost の要求だけ。`Origin` の付いた書く要求も断る（どちらも 403）。
/// - 本文を読めない時は、どの操作も 400（型は `SerializationException`）。
/// - 本文は 4 MiB まで（413）。5 秒で答えられなければ 503。書く操作の 503 は、書けたか分からない（送り直す前に読んで確かめる）。
/// - 誤りの答えは、header `X-Amzn-Errortype` に型の名、本文に `{"message": …}`。
@restJson1
@title("resource-scheduler")
service ResourceScheduler {
    version: "2026-12-31"
    operations: [
        GetHealth
        GetState
        GetLines
        PutLines
        PlacePermit
        ListPermits
        RemovePermit
    ]
    errors: [
        Forbidden
        PayloadTooLarge
        InternalError
        Unavailable
    ]
}

// ---- 共通の形 ----

/// 時刻（RFC 3339）。
@timestampFormat("date-time")
timestamp DateTime

// ---- 誤り ----

/// 受けない要求（`Host` が 127.0.0.1・localhost でない要求・browser の中のページからの書く要求）。どの操作の前でも効く。
@error("client")
@httpError(403)
structure Forbidden {
    @required
    message: String
}

/// 本文が上限より大きい。どの操作の前でも効く。
@error("client")
@httpError(413)
structure PayloadTooLarge {
    @required
    message: String
}

/// server の中で失敗した。訳は server の記録に書き、答えの `message` は決まった字にする。
@error("server")
@httpError(500)
structure InternalError {
    @required
    message: String
}

/// 混んでいる・時間がかかりすぎた。読む操作は、少し待って送り直す。
/// 書く操作は、書けたか分からないので、送り直す前に読む操作（`ListPermits`・`GetLines`）で確かめる。
@error("server")
@httpError(503)
@retryable
structure Unavailable {
    @required
    message: String
}

/// 線の値の組が、resource-scheduler の覚えた組と違う。呼ぶ側の版が古いか新しい。
/// 値を替えた版を入れた時は、DevOps が `PutLines` で覚えた組を替える。
@error("client")
@httpError(409)
structure LinesMismatch {
    @required
    message: String
}

// ---- 動いているか ----

/// 動いているかと、resource-scheduler の今の時刻。
// 試験の例の id は、ほかの repo の定義と 1 度に build する所（roster の cli/gen）で重ならないよう、頭に ResourceScheduler を付ける。
@readonly
@http(method: "GET", uri: "/healthz")
@httpRequestTests([
    {
        id: "ResourceSchedulerGetHealthRequest"
        documentation: "本文も引数も無い"
        protocol: restJson1
        method: "GET"
        uri: "/healthz"
    }
])
@httpResponseTests([
    {
        id: "ResourceSchedulerGetHealthResponse"
        documentation: "状態・バージョン・今の時刻を返す"
        protocol: restJson1
        code: 200
        headers: { "Content-Type": "application/json" }
        body: """
            {"status":"ok","version":"0.1.0","now":"2026-12-31T00:00:00Z"}"""
        bodyMediaType: "application/json"
        params: { status: "ok", version: "0.1.0", now: 1798675200 }
    }
])
@tags(["動いているか"])
operation GetHealth {
    input := {}

    output := {
        /// いつも `ok`。
        @required
        status: String

        /// resource-scheduler のバージョン。
        @required
        version: String

        /// resource-scheduler の今の時刻。
        @required
        now: DateTime
    }
}

// ---- 今の状態 ----

/// 値の出どころが、判じに使えるほど新しいか。
enum SourceStatus {
    /// 使える（取れてから 90 秒以内）。
    FRESH = "fresh"

    /// 古い（取れてから 90 秒を越えた）。
    STALE = "stale"

    /// 取れた時刻が今より先（時計のずれ）。
    FUTURE = "future"

    /// 取れていない。
    MISSING = "missing"
}

/// 値の出どころ 1 つの新しさ。
structure Source {
    /// 出どころの名。`host`（load・コア）・`container`・`pressure`（memory pressure）・`process`。
    @required
    name: String

    @required
    status: SourceStatus

    /// 取れてからの秒（`fresh`・`stale` の時）。先の時刻（`future`）なら、先に進んでいる秒。`missing` なら無い。
    seconds: Long
}

list Sources {
    member: Source
}

/// 名ごとの、使っているコアの数。
structure NamedCores {
    @required
    name: String

    @required
    cores: Double
}

list NamedCoresList {
    member: NamedCores
}

/// host の今の状態（計測 machine-metrics から読んだ値）と、その値が判じに使えるほど新しいか。
///
/// - 計測に聞けない時も 200 で返す。問いが 1 つでも落ちれば `usable` は false で、`metricsError` に訳の鍵が入る。
/// - `usable` が false の間、resource-scheduler は割り当てを自動で出さない。
@readonly
@http(method: "GET", uri: "/state")
@httpRequestTests([
    {
        id: "ResourceSchedulerGetStateRequest"
        documentation: "本文も引数も無い"
        protocol: restJson1
        method: "GET"
        uri: "/state"
    }
])
@httpResponseTests([
    {
        id: "ResourceSchedulerGetStateResponse"
        documentation: "計測に聞けない時: 使えない・出どころは全て missing・訳の鍵"
        protocol: restJson1
        code: 200
        headers: { "Content-Type": "application/json" }
        body: """
            {"now":"2026-12-31T00:00:00Z","usable":false,"sources":[{"name":"host","status":"missing"}],"containers":[],"processes":[],"metricsError":"unreachable"}"""
        bodyMediaType: "application/json"
        params: {
            now: 1798675200
            usable: false
            sources: [
                { name: "host", status: "missing" }
            ]
            containers: []
            processes: []
            metricsError: "unreachable"
        }
    }
])
@tags(["今の状態"])
operation GetState {
    input := {}

    output := {
        /// resource-scheduler の今の時刻（新しさを見た時刻）。
        @required
        now: DateTime

        /// 今の状態を判じに使ってよいか。全ての出どころが新しく、計測への問いが全て答えられ、
        /// `load1`・`cores`・`usedCores`・`memoryPressure` が全て在る時だけ true。
        @required
        usable: Boolean

        /// 出どころごとの新しさ（`host`・`container`・`pressure`・`process` の順）。
        @required
        sources: Sources

        /// 1 分の load average。
        load1: Double

        /// コアの数。
        cores: Integer

        /// 使っているコアの数（1 分の平均）。
        usedCores: Double

        /// memory pressure の段（1 分の内の最大。machine-metrics の値のまま）。
        memoryPressure: Integer

        /// container の名ごとの、使っているコアの数（多い順に 10 まで）。
        @required
        containers: NamedCoresList

        /// process の名ごとの、使っているコアの数（多い順に 10 まで）。
        @required
        processes: NamedCoresList

        /// 計測に聞けなかった訳の鍵（`unreachable`・`timeout`・`returned`・`unreadable`）。聞けた時は無い。
        metricsError: String
    }
}

// ---- 線の値 ----

/// 判じに使う線の値の組。正は呼ぶ側（roster）の定数で、resource-scheduler は受けた組を覚える。
/// 判じる操作は、この組を一緒に受け、覚えた組と違えば 409 `LinesMismatch` で断る（呼ぶ者ごとに違う値で判じない）。
/// どの値も 1 以上。
structure Lines {
    /// 割り当ての長さの上限（分）。
    @required
    maxMinutes: Integer

    /// 先の割り当ての始まりの上限（今からの時間）。
    @required
    maxAheadHours: Integer

    /// 割り当ての内でも、1 分の load がこれ以上なら始めない。
    @required
    loadLimit: Integer

    /// 短い物の 1 回の長さの上限（秒）。
    @required
    shortSeconds: Integer

    /// 短い物を数える窓（分）。
    @required
    shortWindowMinutes: Integer

    /// 窓の内の短い物の回数の上限。
    @required
    shortCount: Integer

    /// 短い物を流してよい load の上限（これ以上なら流さない）。
    @required
    shortLoad: Integer

    /// 手で流す同じ種の、同時の本数の上限。
    @required
    handLimit: Integer

    /// 終わりの知らせの無い回を、流れていると読む長さ（分）。
    @required
    runningMaxMinutes: Integer

    /// 重ねてよい軽い割り当ての数。受けるのは 2 だけ。
    @required
    lightMax: Integer

    /// 軽い割り当ての 2 つ目を置く時と、重なる間の各回の前の load の線（これ以上なら待つ）。
    @required
    lightLoad: Integer

    /// 重なる間に、後から始まった割り当ての回を止める load の線。
    @required
    lightStopLoad: Integer

    /// 軽い割り当ての 1 回の長さの上限（秒）。
    @required
    lightRunSeconds: Integer

    /// 回数の欄（`runs`・`per30`）の上限。
    @required
    maxRuns: Integer

    /// `per30` の窓（分）。
    @required
    per30Minutes: Integer
}

/// 覚えている線の値の組を読む。
@readonly
@http(method: "GET", uri: "/lines")
@tags(["線の値"])
operation GetLines {
    input := {}

    output := {
        /// 覚えている組。まだ 1 度も受けていなければ無い。
        lines: Lines
    }
}

/// 覚えている線の値の組を替える（DevOps が、値を替えた版を入れた時に呼ぶ）。
@idempotent
@http(method: "PUT", uri: "/lines")
@tags(["線の値"])
operation PutLines {
    input := {
        @required
        lines: Lines

        /// 替えた者の名（記録に残す）。
        @required
        by: String
    }

    output := {
        @required
        lines: Lines
    }

    errors: [
        ValidationException
    ]
}

// ---- 割り当て ----

/// 割り当ての種（何を流してよいか）。
enum Kind {
    CARGO = "cargo"
    VITEST = "vitest"
    PLAYWRIGHT = "playwright"
    IMAGE = "image"
    SCRIPT = "script"
    BLENDER = "blender"
}

list Kinds {
    member: Kind
}

/// CPU の割り当て 1 つ。
structure Permit {
    /// resource-scheduler が付けた番号。
    @required
    id: Long

    /// 割り当てを受けるメンバーの Key。
    @required
    key: String

    /// 割り当てた者の project の名。
    @required
    project: String

    /// 何を流すか。
    @required
    what: String

    /// 始まり。
    @required
    from: DateTime

    /// いつまで。
    @required
    until: DateTime

    /// 軽い割り当て（別の Key の軽い割り当て 1 つと重ねてよい）。
    @required
    light: Boolean

    /// 素で打つ印。
    @required
    raw: Boolean

    /// push を待たせる印。
    @required
    holdsPushes: Boolean

    /// 種。空なら、種を絞らない。
    @required
    kinds: Kinds

    /// 割り当ての内の回数の上限。
    runs: Integer

    /// 30 分の内の回数の上限。
    per30: Integer
}

list Permits {
    member: Permit
}

/// 割り当てを置いた結果。
enum PlaceOutcome {
    /// 置いた。
    PLACED = "placed"

    /// 時刻の重なる割り当てが在るので、置いていない。
    BUSY = "busy"

    /// 軽い割り当ての 2 つ目で、load が線以上なので、置いていない。
    LOAD = "load"
}

/// 割り当てを置く。重なりの判じと書き込みを、1 つの transaction でする。
///
/// - 時刻の重なる割り当てが無ければ置く。
/// - 重なる割り当てが在れば置かない（`busy`）。ただし軽い割り当ては、別の Key の軽い割り当て 1 つとだけ重ねてよい
///   （始まりの秒が同じ物とは重ねない）。その時は `load1` が要り、線（`lightLoad`）以上なら置かない（`load`）。
/// - 置かなかった時は、重なる割り当てと、同じ長さが入るいちばん早い始まりを返す。
/// - どの結果も 200 で返す。置いたかは `outcome` で見る。
@http(method: "POST", uri: "/permits")
@tags(["割り当て"])
operation PlacePermit {
    input := {
        /// 割り当てを受けるメンバーの Key（空白と `|` を含まない）。
        @required
        key: String

        /// 割り当てる者の project の名。
        @required
        project: String

        /// 何を流すか（1 行。` | ` を含まない）。
        @required
        what: String

        /// 長さ（分。1 から `maxMinutes` まで）。
        @required
        minutes: Integer

        /// 始まり。無ければ今。今より前と、今から `maxAheadHours` より先は断る。
        start: DateTime

        /// 軽い割り当て。種が要り、種は cargo・vitest・playwright だけ。`raw`・`holdsPushes` と並べない。
        light: Boolean

        raw: Boolean

        holdsPushes: Boolean

        kinds: Kinds

        /// 割り当ての内の回数の上限（1 から `maxRuns` まで）。
        runs: Integer

        /// 30 分の内の回数の上限（1 から `maxRuns` まで。`runs` 以下）。
        per30: Integer

        /// 呼ぶ側が host で読んだ 1 分の load。軽い割り当てを重ねる時にだけ使う。
        load1: Double

        @required
        lines: Lines

        /// 置く者の名（記録に残す）。
        @required
        by: String
    }

    output := {
        @required
        outcome: PlaceOutcome

        /// 置いた割り当て（`placed` の時）。
        permit: Permit

        /// 重なる割り当て（`busy`・`load` の時）。
        @required
        holding: Permits

        /// 同じ長さの割り当てが入る、いちばん早い始まり（`busy` の時）。
        free: DateTime

        /// 判じた時の今。
        @required
        now: DateTime
    }

    errors: [
        ValidationException
        LinesMismatch
    ]
}

/// 今効いている割り当てと、先の割り当て（いつまでが今より後で、消していない物）。始まりの順。
@readonly
@http(method: "GET", uri: "/permits")
@tags(["割り当て"])
operation ListPermits {
    input := {}

    output := {
        @required
        permits: Permits

        @required
        now: DateTime
    }
}

/// 割り当ての消し方。
enum RemoveHow {
    /// 始まった割り当てを終える。
    END = "end"

    /// まだ始まっていない割り当てを取り消す。
    CANCEL = "cancel"
}

/// 割り当てを消す。Key と始まり（秒まで）の両方が合う割り当てだけを消す。
///
/// - `end` は始まった割り当てだけ、`cancel` はまだ始まっていない割り当てだけを消す。
/// - 合う割り当てが無ければ、何も消さずに `removed: false` を返す（遅れて届いた知らせで、後の割り当てを消さないため）。
/// - 消した割り当ても、歴史として DB に残る。
@http(method: "POST", uri: "/permits/remove")
@tags(["割り当て"])
operation RemovePermit {
    input := {
        @required
        key: String

        /// 消す割り当ての始まり。
        @required
        from: DateTime

        @required
        how: RemoveHow

        /// 消す者の名（記録に残す）。
        @required
        by: String
    }

    output := {
        @required
        removed: Boolean

        /// 消した割り当て。
        permit: Permit

        /// 消さなかった時の、その Key の残っている割り当て。
        @required
        others: Permits
    }

    errors: [
        ValidationException
    ]
}
