//! 道筋と DB の試験: 一時の DB を作り、Router に直に要求を通す。計測は、手元の口で待ち受ける作り物に繋ぐ。
// 試験の道具は、一時の folder を作る・消す・file の形を見るのに同期の std::fs を使う（clippy.toml の断りを外す）。
#![allow(clippy::disallowed_methods)]

use std::future::IntoFuture;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use resource_scheduler::app;
use resource_scheduler::db::Db;
use resource_scheduler::metrics::Metrics;
use resource_scheduler_core::asks;
use serde_json::{Value, json};
use tower::ServiceExt;

/// 一時の folder。落とすと消す。
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "resource-scheduler-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("一時の folder を作る");
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 一時の DB と、それを読む Router。
struct App {
    router: Router,
    _dir: TempDir,
}

impl App {
    /// 計測に繋がらない物（誰も待ち受けない口を指す）。
    async fn new() -> App {
        App::with_metrics(Metrics::new("http://127.0.0.1:1")).await
    }

    async fn with_metrics(metrics: Metrics) -> App {
        let dir = TempDir::new();
        let db = Db::open(&dir.0.join("resource-scheduler.db"))
            .await
            .expect("DB を開く");
        App {
            router: app(Arc::new(db), Arc::new(metrics)),
            _dir: dir,
        }
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        host: Option<&str>,
        origin: Option<&str>,
        body: Body,
    ) -> (StatusCode, Option<String>, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(host) = host {
            request = request.header("host", host);
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).expect("要求を作る"))
            .await
            .expect("答える");
        let status = response.status();
        let kind = response
            .headers()
            .get("x-amzn-errortype")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("本文を読む")
            .to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).expect("本文が JSON")
        };
        (status, kind, value)
    }
}

#[tokio::test]
async fn healthz_answers_with_version() {
    let app = App::new().await;
    let (status, _, body) = app
        .send(
            Method::GET,
            "/healthz",
            Some("127.0.0.1:8812"),
            None,
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert!(body["now"].as_str().is_some_and(|s| s.ends_with('Z')));
}

#[tokio::test]
async fn other_hosts_are_forbidden() {
    let app = App::new().await;
    for host in [
        Some("resource-scheduler.box:8080"),
        Some("example.com"),
        Some("127.0.0.1.example.com"),
        None,
    ] {
        let (status, kind, _) = app
            .send(Method::GET, "/healthz", host, None, Body::empty())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{host:?}");
        assert_eq!(kind.as_deref(), Some("Forbidden"));
    }
    let (status, _, _) = app
        .send(
            Method::GET,
            "/healthz",
            Some("localhost:8812"),
            None,
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn writes_from_pages_are_forbidden() {
    let app = App::new().await;
    let (status, kind, _) = app
        .send(
            Method::POST,
            "/healthz",
            Some("127.0.0.1"),
            Some("http://example.com"),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(kind.as_deref(), Some("Forbidden"));
}

#[tokio::test]
async fn large_bodies_are_refused() {
    let app = App::new().await;
    let body = Body::from(vec![b' '; resource_scheduler::BODY_LIMIT + 1]);
    let (status, kind, _) = app
        .send(Method::POST, "/healthz", Some("127.0.0.1"), None, body)
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(kind.as_deref(), Some("PayloadTooLarge"));
}

/// DB と WAL・共有の記憶の file が、持ち主だけの形（600）で作られる。前に 644 で在った file も 600 に直す。
#[tokio::test]
async fn db_files_are_owner_only() {
    let dir = TempDir::new();
    let path = dir.0.join("resource-scheduler.db");
    let db = Db::open(&path).await.expect("DB を開く");
    for suffix in ["", "-wal", "-shm"] {
        let file = PathBuf::from(format!("{}{suffix}", path.display()));
        let mode = std::fs::metadata(&file)
            .expect("file が在る")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "{}", file.display());
    }
    db.close().await;

    let old = dir.0.join("old.db");
    std::fs::write(&old, b"").expect("空の file を置く");
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).expect("644 にする");
    let db = Db::open(&old).await.expect("644 の DB を開く");
    let mode = std::fs::metadata(&old)
        .expect("file が在る")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    db.close().await;
}

/// 開き直しても移行は 1 度だけ流れ、表がそろう。
#[tokio::test]
async fn migrations_run_once() {
    let dir = TempDir::new();
    let path = dir.0.join("resource-scheduler.db");
    Db::open(&path).await.expect("1 度目").close().await;
    Db::open(&path).await.expect("2 度目").close().await;
}

// ---- 今の状態（計測の作り物に繋ぐ） ----

/// 作り物の計測が受けた要求（method・path・query の字）。
type Seen = Arc<Mutex<Vec<(Method, String, String)>>>;

/// 作り物の計測（Prometheus の代わり）。`answer` は、表の問いの字を受けて、status と本文を返す。
struct FakeMetrics {
    api: String,
    seen: Seen,
}

impl FakeMetrics {
    async fn start(
        answer: impl Fn(&'static str) -> (StatusCode, String) + Clone + Send + Sync + 'static,
    ) -> FakeMetrics {
        FakeMetrics::start_slow(answer, Duration::ZERO).await
    }

    async fn start_slow(
        answer: impl Fn(&'static str) -> (StatusCode, String) + Clone + Send + Sync + 'static,
        delay: Duration,
    ) -> FakeMetrics {
        let seen: Seen = Arc::default();
        let log = seen.clone();
        let router = Router::new().fallback(move |request: Request<Body>| {
            let log = log.clone();
            let answer = answer.clone();
            async move {
                let query = request.uri().query().unwrap_or_default().to_owned();
                log.lock().expect("鍵").push((
                    request.method().clone(),
                    request.uri().path().to_owned(),
                    query.clone(),
                ));
                tokio::time::sleep(delay).await;
                // 表の問いを、送る時と同じ形にした字と突き合わせる。表に無い字なら 400。
                match asks::ALL
                    .iter()
                    .find(|ask| query == format!("query={}", asks::encode(ask)))
                {
                    Some(ask) => answer(ask),
                    None => (StatusCode::BAD_REQUEST, String::new()),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("口を取る");
        let api = format!("http://{}", listener.local_addr().expect("口を読む"));
        tokio::spawn(axum::serve(listener, router).into_future());
        FakeMetrics { api, seen }
    }
}

fn vector(series: &[(&[(&str, &str)], f64)]) -> (StatusCode, String) {
    let result: Vec<Value> = series
        .iter()
        .map(|(labels, value)| {
            let metric: serde_json::Map<String, Value> = labels
                .iter()
                .map(|(name, text)| ((*name).to_owned(), json!(text)))
                .collect();
            json!({ "metric": metric, "value": [0, value.to_string()] })
        })
        .collect();
    (
        StatusCode::OK,
        json!({ "status": "success", "data": { "resultType": "vector", "result": result } })
            .to_string(),
    )
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("時計")
        .as_secs_f64()
}

/// 全ての値が揃った答え。`pressure_at` は、memory pressure を取る部の最後に取れた時刻。
fn full(ask: &'static str, at: f64, pressure_at: f64) -> (StatusCode, String) {
    match ask {
        asks::LOAD1 => vector(&[(&[], 3.5)]),
        asks::HOST_SAMPLED_AT => vector(&[(&[], at)]),
        asks::CORES => vector(&[(&[], 10.0)]),
        asks::USED_CORES => vector(&[(&[], 2.25)]),
        asks::MEMORY_PRESSURE => vector(&[(&[], 2.0)]),
        asks::PART_SAMPLED_AT => vector(&[
            (&[("part", "container")], at),
            (&[("part", "pressure")], pressure_at),
            (&[("part", "process")], at),
        ]),
        asks::CONTAINERS => vector(&[(&[("id", "small.box")], 0.1), (&[("id", "big.box")], 0.7)]),
        asks::PROCESSES => vector(&[(&[("name", "worker")], 0.4)]),
        _ => (StatusCode::BAD_REQUEST, String::new()),
    }
}

async fn get_state(app: &App) -> Value {
    let (status, _, body) = app
        .send(
            Method::GET,
            "/state",
            Some("127.0.0.1:8812"),
            None,
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    body
}

fn source<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["sources"]
        .as_array()
        .expect("sources は並び")
        .iter()
        .find(|s| s["name"] == name)
        .expect("出どころが在る")
}

#[tokio::test]
async fn state_is_usable_when_every_source_is_fresh() {
    let at = unix_now() - 10.0;
    let fake = FakeMetrics::start(move |ask| full(ask, at, at)).await;
    let app = App::with_metrics(Metrics::new(&fake.api)).await;
    let body = get_state(&app).await;
    assert_eq!(body["usable"], true);
    assert_eq!(body["load1"], 3.5);
    assert_eq!(body["cores"], 10);
    assert_eq!(body["usedCores"], 2.25);
    assert_eq!(body["memoryPressure"], 2);
    // 多い順。
    assert_eq!(body["containers"][0]["name"], "big.box");
    assert_eq!(body["containers"][1]["name"], "small.box");
    assert_eq!(body["processes"][0]["name"], "worker");
    assert!(body.get("metricsError").is_none());
    for name in ["host", "container", "pressure", "process"] {
        assert_eq!(source(&body, name)["status"], "fresh", "{name}");
    }
}

#[tokio::test]
async fn state_sends_only_get_queries_from_the_table() {
    let at = unix_now();
    let fake = FakeMetrics::start(move |ask| full(ask, at, at)).await;
    let app = App::with_metrics(Metrics::new(&fake.api)).await;
    get_state(&app).await;
    let seen = fake.seen.lock().expect("鍵").clone();
    assert_eq!(seen.len(), asks::ALL.len());
    let mut wanted: Vec<String> = asks::ALL
        .iter()
        .map(|ask| format!("query={}", asks::encode(ask)))
        .collect();
    wanted.sort();
    let mut got: Vec<String> = seen.iter().map(|(_, _, query)| query.clone()).collect();
    got.sort();
    assert_eq!(got, wanted);
    for (method, path, _) in &seen {
        assert_eq!(method, Method::GET);
        assert_eq!(path, "/api/v1/query");
    }
}

#[tokio::test]
async fn state_is_not_usable_when_memory_pressure_is_stale() {
    let at = unix_now() - 10.0;
    let fake = FakeMetrics::start(move |ask| full(ask, at, at - 200.0)).await;
    let app = App::with_metrics(Metrics::new(&fake.api)).await;
    let body = get_state(&app).await;
    assert_eq!(body["usable"], false);
    assert_eq!(source(&body, "host")["status"], "fresh");
    assert_eq!(source(&body, "pressure")["status"], "stale");
    assert!(source(&body, "pressure")["seconds"].as_i64().expect("秒") >= 210);
    // 値そのものは出す（使うかは usable で決める）。
    assert_eq!(body["memoryPressure"], 2);
}

#[tokio::test]
async fn state_treats_empty_series_as_missing() {
    let fake = FakeMetrics::start(|_| vector(&[])).await;
    let app = App::with_metrics(Metrics::new(&fake.api)).await;
    let body = get_state(&app).await;
    assert_eq!(body["usable"], false);
    for name in ["host", "container", "pressure", "process"] {
        assert_eq!(source(&body, name)["status"], "missing", "{name}");
        assert!(source(&body, name).get("seconds").is_none());
    }
    assert!(body.get("load1").is_none());
    assert_eq!(body["containers"], json!([]));
    // 聞けてはいる。
    assert!(body.get("metricsError").is_none());
}

#[tokio::test]
async fn state_answers_when_metrics_are_unreachable() {
    let app = App::new().await;
    let body = get_state(&app).await;
    assert_eq!(body["usable"], false);
    assert_eq!(body["metricsError"], "unreachable");
    assert_eq!(source(&body, "host")["status"], "missing");
}

#[tokio::test]
async fn state_reports_an_error_answer_from_metrics() {
    let fake = FakeMetrics::start(|_| (StatusCode::INTERNAL_SERVER_ERROR, String::new())).await;
    let app = App::with_metrics(Metrics::new(&fake.api)).await;
    let body = get_state(&app).await;
    assert_eq!(body["usable"], false);
    assert_eq!(body["metricsError"], "returned");
}

#[tokio::test]
async fn state_reports_an_unreadable_answer_from_metrics() {
    let fake = FakeMetrics::start(|_| (StatusCode::OK, "not json".to_owned())).await;
    let app = App::with_metrics(Metrics::new(&fake.api)).await;
    let body = get_state(&app).await;
    assert_eq!(body["usable"], false);
    assert_eq!(body["metricsError"], "unreadable");
}

#[tokio::test]
async fn state_gives_up_when_metrics_are_slow() {
    let at = unix_now();
    let fake = FakeMetrics::start_slow(move |ask| full(ask, at, at), Duration::from_secs(2)).await;
    let metrics = Metrics::with_timeout(&fake.api, Duration::from_millis(100));
    let app = App::with_metrics(metrics).await;
    let body = get_state(&app).await;
    assert_eq!(body["usable"], false);
    assert_eq!(body["metricsError"], "timeout");
    assert!(body.get("load1").is_none());
}

#[tokio::test]
async fn state_is_not_usable_when_one_ask_fails() {
    let at = unix_now() - 10.0;
    let fake = FakeMetrics::start(move |ask| {
        if ask == asks::USED_CORES {
            (StatusCode::INTERNAL_SERVER_ERROR, String::new())
        } else {
            full(ask, at, at)
        }
    })
    .await;
    let app = App::with_metrics(Metrics::new(&fake.api)).await;
    let body = get_state(&app).await;
    // 時刻は全て新しいが、問いが 1 つ落ちたので使えない。
    assert_eq!(source(&body, "host")["status"], "fresh");
    assert_eq!(body["usable"], false);
    assert_eq!(body["metricsError"], "returned");
    // 読めた値は出す。
    assert_eq!(body["load1"], 3.5);
    assert!(body.get("usedCores").is_none());
}

#[tokio::test]
async fn state_is_not_usable_when_a_value_series_is_empty() {
    let at = unix_now() - 10.0;
    for empty in [asks::LOAD1, asks::MEMORY_PRESSURE] {
        let fake = FakeMetrics::start(move |ask| {
            if ask == empty {
                vector(&[])
            } else {
                full(ask, at, at)
            }
        })
        .await;
        let app = App::with_metrics(Metrics::new(&fake.api)).await;
        let body = get_state(&app).await;
        for name in ["host", "container", "pressure", "process"] {
            assert_eq!(source(&body, name)["status"], "fresh", "{empty}: {name}");
        }
        assert_eq!(body["usable"], false, "{empty}");
        assert!(body.get("metricsError").is_none(), "{empty}");
    }
}

#[tokio::test]
async fn state_takes_the_oldest_time_when_a_part_has_two_series() {
    let at = unix_now() - 10.0;
    let fake = FakeMetrics::start(move |ask| {
        if ask == asks::PART_SAMPLED_AT {
            vector(&[
                (&[("part", "container")], at),
                (&[("part", "pressure"), ("instance", "a")], at),
                (&[("part", "pressure"), ("instance", "b")], at - 300.0),
                (&[("part", "process")], at),
            ])
        } else {
            full(ask, at, at)
        }
    })
    .await;
    let app = App::with_metrics(Metrics::new(&fake.api)).await;
    let body = get_state(&app).await;
    assert_eq!(source(&body, "pressure")["status"], "stale");
    assert_eq!(body["usable"], false);
}
