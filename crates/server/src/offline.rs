//! server を起こさずに、DB へ操作を 1 つ打つ（binary の副命令の中身）。
//!
//! 網を通さず、同じ Router（守りの層・判じ・transaction も同じ）へじかに 1 つ送る。環境の受け持ちが、
//! 止めた container の volume の DB を「手の道の間」にする時などに使う。
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use crate::db::Db;
use crate::metrics::Metrics;
use crate::patrol::Patrol;

/// 1 つの操作を待つ長さ。止めた server の DB に打つので、守りの層のいつもの時間切れ（5 秒）では切らない
/// （大きな記録を入れる途中で「入ったか分からない」にしない）。
const TIMEOUT: Duration = Duration::from_secs(600);

/// 操作を 1 つ送り、状態と本文（JSON の字）を返す。`body` が無ければ、本文を付けない。
pub async fn call(
    db: Arc<Db>,
    method: Method,
    path: &str,
    body: Option<String>,
) -> Result<(StatusCode, String), Box<dyn std::error::Error>> {
    // 計測は読まない操作だけを打つ。誰も待ち受けない口を指しておく。
    // 見回りは回さない（心拍は、今起きた物として渡す）。
    let router = crate::app_with(
        db,
        Arc::new(Metrics::new("http://127.0.0.1:1")),
        Arc::new(Patrol::starting()),
        TIMEOUT,
    );
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1");
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let request = request.body(body.map_or_else(Body::empty, Body::from))?;
    let response = router.oneshot(request).await?;
    let status = response.status();
    let bytes = response.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}
