$version: "2"

// resource-scheduler の API の定義。server の骨（crates/resource-scheduler-sdk/）を、ここから ci/gen.sh で作る。
// 呼ぶ側（roster）の client は、roster の cli/gen/gen.sh が、release の tag のこの定義から作る。
// 割り当て・回・頼みの操作は、後の PR で足す。
namespace dev.resourcescheduler

use aws.protocols#restJson1
use smithy.test#httpRequestTests
use smithy.test#httpResponseTests

/// CPU 負荷の高い命令に資源の割り当てを出す、手元のサーバー。
///
/// - URL は `http://127.0.0.1:8812/`。
/// - 受けるのは、`Host` が 127.0.0.1・localhost の要求だけ。`Origin` の付いた書く要求も断る（どちらも 403）。
/// - 本文を読めない時は、どの操作も 400（型は `SerializationException`）。
/// - 本文は 4 MiB まで（413）。5 秒で答えられなければ 503。
/// - 誤りの答えは、header `X-Amzn-Errortype` に型の名、本文に `{"message": …}`。
@restJson1
@title("resource-scheduler")
service ResourceScheduler {
    version: "2026-12-31"
    operations: [
        GetHealth
        GetState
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

/// 混んでいる・時間がかかりすぎた。少し待って送り直す。
@error("server")
@httpError(503)
@retryable
structure Unavailable {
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
