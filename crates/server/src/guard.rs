//! 守りの層。生成した道の前に、外から順に掛ける（[`crate::app_with`]）:
//!
//! 1. [`stamp`]: どの答えにも型の推し量りを止める header などを付ける（断った答えにも付く）。
//! 2. 問い合わせごとの記録の 1 行（tower-http の TraceLayer。断った物も残る）。
//! 3. [`guard`]: `Host` と `Origin` で断る。`HEAD` は `GET` と同じに答え、本文を捨てる。
//! 4. [`timeout`]: 答えの頭までに時間がかかりすぎれば 503。
//! 5. [`limit`]: 本文を上限まで読む。超えれば 413（生成した骨は本文を自分で読むので、axum の上限が掛からない）。
//!
//! 断る答えは、生成した層の誤りと同じ restJson1 の形（[`reply`]）。型は定義の `Forbidden`・`PayloadTooLarge`・
//! `Unavailable` で、どの操作の誤りにも入っている（service の errors）。
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use http_body_util::{BodyExt, LengthLimitError, Limited};

use crate::BODY_LIMIT;
use crate::errors::reply;

/// host（resource-scheduler を動かす環境）の中からの要求だけを受ける。
/// - `Host` が 127.0.0.1・localhost でなければ断る（外の site が名前を付け替えて届ける要求を防ぐ）。
///   同じ network の container の中から読む側は、`resource-scheduler.box:8080` に `Host: 127.0.0.1` を付け替えて送る。
/// - `GET`・`HEAD` のほかの要求に `Origin` が付いていれば断る（browser の中のページからは書かせない。roster は付けない）。
pub async fn guard(mut request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.rsplit_once(':').map_or(v, |(name, _port)| name));
    if !matches!(host, Some("127.0.0.1" | "localhost")) {
        return reply(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "Host が 127.0.0.1 か localhost の要求だけを受ける",
        );
    }
    if request.method() != Method::GET
        && request.method() != Method::HEAD
        && request.headers().contains_key(header::ORIGIN)
    {
        return reply(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "browser の中のページからの書く要求は受けない",
        );
    }
    let head = request.method() == Method::HEAD;
    if head {
        *request.method_mut() = Method::GET;
    }
    let response = next.run(request).await;
    if head {
        let (mut parts, body) = response.into_parts();
        if !parts.headers.contains_key(header::CONTENT_LENGTH)
            && let Some(len) = http_body::Body::size_hint(&body).exact()
        {
            parts
                .headers
                .insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        }
        Response::from_parts(parts, Body::empty())
    } else {
        response
    }
}

/// `limit` の内に答えの頭を返せなければ、503 で返す（待っている物は捨てる）。
///
/// 書く操作は、待つのをやめた後も commit まで走る（`detached`）。その 503 は「書けたか分からない」なので、
/// 答えの字で、送り直す前に読んで確かめるように言う（そのまま送り直すと、先の呼びが置いた自分の割り当てに当たる）。
pub async fn timeout(State(limit): State<Duration>, request: Request, next: Next) -> Response {
    let reads = request.method() == Method::GET || request.method() == Method::HEAD;
    match tokio::time::timeout(limit, next.run(request)).await {
        Ok(response) => response,
        Err(_) => reply(
            StatusCode::SERVICE_UNAVAILABLE,
            "Unavailable",
            &format!(
                "時間がかかりすぎた（{} ms）。{}",
                limit.as_millis(),
                if reads { RETRY_READ } else { RETRY_WRITE }
            ),
        ),
    }
}

/// 読む操作が時間切れの時の案内。
const RETRY_READ: &str = "少し待ってから送り直す";

/// 書く操作が時間切れの時の案内。
const RETRY_WRITE: &str =
    "書けたか分からない。送り直す前に、読む操作（GET /permits・GET /lines）で確かめる";

/// 本文を [`BODY_LIMIT`] まで読んでから通す。超えれば 413 で断る。
pub async fn limit(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    match Limited::new(body, BODY_LIMIT).collect().await {
        Ok(body) => {
            next.run(Request::from_parts(parts, Body::from(body.to_bytes())))
                .await
        }
        Err(e) if e.is::<LengthLimitError>() => reply(
            StatusCode::PAYLOAD_TOO_LARGE,
            "PayloadTooLarge",
            &format!(
                "本文が大きすぎる（{} MiB まで）",
                BODY_LIMIT / (1024 * 1024)
            ),
        ),
        Err(e) => {
            tracing::info!(error = %e, "unreadable body");
            reply(
                StatusCode::BAD_REQUEST,
                "SerializationException",
                "本文を読めない",
            )
        }
    }
}

/// どの答えにも、型の推し量りを止める header と、referrer を送らせない header を付ける。
pub async fn stamp(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::middleware;
    use axum::routing::get;
    use tower::ServiceExt;

    use super::*;

    async fn slow() -> &'static str {
        tokio::time::sleep(Duration::from_secs(30)).await;
        ""
    }

    /// 時間切れの答えの `message`。
    async fn timed_out(method: Method) -> String {
        let router = Router::new().route("/slow", get(slow).post(slow)).layer(
            middleware::from_fn_with_state(Duration::from_millis(10), timeout),
        );
        let request = Request::builder()
            .method(method)
            .uri("/slow")
            .body(Body::empty())
            .expect("要求を作る");
        let response = router.oneshot(request).await.expect("答え");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("本文")
            .to_bytes();
        String::from_utf8(body.to_vec()).expect("字")
    }

    #[tokio::test]
    async fn a_timed_out_read_says_to_send_again() {
        let message = timed_out(Method::GET).await;
        assert!(message.contains(RETRY_READ), "{message}");
        assert!(!message.contains("書けたか分からない"), "{message}");
    }

    #[tokio::test]
    async fn a_timed_out_write_says_to_read_before_sending_again() {
        let message = timed_out(Method::POST).await;
        assert!(message.contains("書けたか分からない"), "{message}");
        assert!(message.contains("GET /permits"), "{message}");
    }
}
