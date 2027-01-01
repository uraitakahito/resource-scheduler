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
use resource_scheduler::patrol::{self, Patrol};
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
    /// 試験が行を直に書き替える時に使う（時刻を過去にする など）。
    db: Arc<Db>,
    /// 見回りの心拍（試験は、見回りを手で 1 回ずつ回す）。
    patrol: Arc<Patrol>,
    _dir: TempDir,
}

impl App {
    /// 計測に繋がらない物（誰も待ち受けない口を指す）。
    async fn new() -> App {
        App::with_metrics(Metrics::new("http://127.0.0.1:1")).await
    }

    async fn with_metrics(metrics: Metrics) -> App {
        App::with_patrol(metrics, Patrol::starting()).await
    }

    async fn with_patrol(metrics: Metrics, patrol: Patrol) -> App {
        let patrol = Arc::new(patrol);
        let dir = TempDir::new();
        let db = Db::open(&dir.0.join("resource-scheduler.db"))
            .await
            .expect("DB を開く");
        let db = Arc::new(db);
        App {
            router: app(db.clone(), Arc::new(metrics), patrol.clone()),
            db,
            patrol,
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

// ---- 線の値と割り当て ----

/// 試験で使う線の値の組（API の形）。
fn lines() -> Value {
    json!({
        "maxMinutes": 60, "maxAheadHours": 24, "loadLimit": 50, "shortSeconds": 60,
        "shortWindowMinutes": 30, "shortCount": 3, "shortLoad": 20, "handLimit": 1,
        "runningMaxMinutes": 90, "lightMax": 2, "lightLoad": 20, "lightStopLoad": 40,
        "lightRunSeconds": 300, "maxRuns": 99, "per30Minutes": 30, "blenderRunSeconds": 600
    })
}

/// 覚えた組の答え: 送った組（0.5.0 の呼ぶ側と同じく `pairRunMinutes` が無い）に、既定の 10 を足した物（local-91 の C）。
fn answered_lines() -> Value {
    let mut out = lines();
    out["pairRunMinutes"] = json!(10);
    out
}

impl App {
    /// JSON の本文を送る。
    async fn json(
        &self,
        method: Method,
        uri: &str,
        body: Value,
    ) -> (StatusCode, Option<String>, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1:8812")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("要求を作る");
        let response = self.router.clone().oneshot(request).await.expect("答える");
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

    async fn get(&self, uri: &str) -> Value {
        let (status, _, body) = self
            .send(
                Method::GET,
                uri,
                Some("127.0.0.1:8812"),
                None,
                Body::empty(),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        body
    }

    /// 割り当てを置く。`extra` の欄を、既定の頼み（30 分・重い割り当て）に重ねる。
    async fn place(&self, key: &str, extra: Value) -> (StatusCode, Option<String>, Value) {
        let mut body = json!({
            "key": key, "project": "project-a", "what": "cargo test（3 回まで）",
            "minutes": 30, "lines": lines(), "by": "devops-a"
        });
        for (name, value) in extra.as_object().expect("欄の表") {
            body[name] = value.clone();
        }
        self.json(Method::POST, "/permits", body).await
    }
}

/// 秒（Unix）を RFC 3339 の字にする（試験が送る時刻）。
fn rfc3339(secs: i64) -> String {
    aws_smithy_types::DateTime::from_secs(secs)
        .fmt(aws_smithy_types::date_time::Format::DateTime)
        .expect("時刻の字")
}

fn secs_of(value: &Value) -> i64 {
    aws_smithy_types::DateTime::from_str(
        value.as_str().expect("時刻の字"),
        aws_smithy_types::date_time::Format::DateTime,
    )
    .expect("時刻を読む")
    .secs()
}

#[tokio::test]
async fn lines_are_remembered_from_the_first_judging_call() {
    let app = App::new().await;
    assert!(app.get("/lines").await.get("lines").is_none());
    let (status, _, body) = app.place("member-a", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["outcome"], "placed");
    assert_eq!(app.get("/lines").await["lines"], answered_lines());
}

#[tokio::test]
async fn the_optional_pair_run_minutes_is_read_as_10_when_missing_and_checked_when_sent() {
    let app = App::new().await;
    // 前のバージョンの呼ぶ側の組（欄が無い）で覚える。
    app.place("member-a", json!({})).await;
    let later = || rfc3339(unix_now() as i64 + 7200);
    // 新しい呼ぶ側が既定と同じ 10 を送れば合う。
    let mut same = lines();
    same["pairRunMinutes"] = json!(10);
    let (status, _, _) = app
        .place("member-b", json!({ "lines": same, "start": later() }))
        .await;
    assert_eq!(status, StatusCode::OK);
    // 違う値は 409。
    let mut other = lines();
    other["pairRunMinutes"] = json!(12);
    let (status, kind, body) = app
        .place("member-c", json!({ "lines": other, "start": later() }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(kind.as_deref(), Some("LinesMismatch"));
    assert!(
        body["message"]
            .as_str()
            .expect("字")
            .contains("pairRunMinutes")
    );
}

#[tokio::test]
async fn a_call_with_different_lines_is_refused() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    let mut other = lines();
    other["loadLimit"] = json!(60);
    let (status, kind, body) = app
        .place(
            "member-b",
            json!({ "lines": other, "start": rfc3339(unix_now() as i64 + 7200) }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(kind.as_deref(), Some("LinesMismatch"));
    assert!(body["message"].as_str().expect("字").contains("loadLimit"));
    // 置いていない。
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .expect("並び")
            .len(),
        1
    );

    // DevOps が組を替えれば、新しい組の呼びが通り、前の組の呼びが断られる。
    let (status, _, _) = app
        .json(
            Method::PUT,
            "/lines",
            json!({ "lines": other, "by": "devops-a" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = app
        .place(
            "member-b",
            json!({ "lines": other, "start": rfc3339(unix_now() as i64 + 7200) }),
        )
        .await;
    assert_eq!(
        (status, &body["outcome"]),
        (StatusCode::OK, &json!("placed"))
    );
    let (status, _, _) = app
        .place(
            "member-c",
            json!({ "start": rfc3339(unix_now() as i64 + 14400) }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn lines_with_a_zero_are_invalid() {
    let app = App::new().await;
    let mut zero = lines();
    zero["lightMax"] = json!(0);
    let (status, kind, _) = app
        .json(
            Method::PUT,
            "/lines",
            json!({ "lines": zero, "by": "devops-a" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(kind.as_deref(), Some("ValidationException"));
}

#[tokio::test]
async fn lines_with_a_light_max_other_than_two_are_invalid() {
    let app = App::new().await;
    let mut three = lines();
    three["lightMax"] = json!(3);
    let (status, kind, body) = app
        .json(
            Method::PUT,
            "/lines",
            json!({ "lines": three, "by": "devops-a" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(kind.as_deref(), Some("ValidationException"));
    assert!(
        body["message"].as_str().expect("字").contains("lightMax"),
        "{body}"
    );
}

#[tokio::test]
async fn a_permit_past_its_until_is_not_removed() {
    let app = App::new().await;
    let (_, _, placed) = app.place("member-a", json!({})).await;
    let from = secs_of(&placed["permit"]["from"]);
    // 始まりといつまでを過去へずらす（いつまでを過ぎた割り当てにする）。
    sqlx::query("update permits set from_at = from_at - 7200, until_at = until_at - 7200")
        .execute(app.db.write())
        .await
        .expect("行を書き替える");
    let (status, _, body) = app
        .json(
            Method::POST,
            "/permits/remove",
            json!({ "key": "member-a", "from": rfc3339(from - 7200), "how": "end", "by": "devops-a" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["removed"], false);
    assert_eq!(body["others"], json!([]));
}

#[tokio::test]
async fn an_overlapping_permit_waits_and_gets_the_next_free_start() {
    let app = App::new().await;
    let (_, _, first) = app.place("member-a", json!({})).await;
    assert_eq!(first["outcome"], "placed");
    assert_eq!(first["permit"]["key"], "member-a");
    assert_eq!(first["permit"]["light"], false);
    let until = secs_of(&first["permit"]["until"]);
    assert_eq!(until - secs_of(&first["permit"]["from"]), 1800);

    let (status, _, second) = app.place("member-b", json!({ "minutes": 20 })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["outcome"], "busy");
    assert!(second.get("permit").is_none());
    assert_eq!(second["holding"][0]["key"], "member-a");
    assert_eq!(secs_of(&second["free"]), until);

    // 空く始まりを名指せば置ける（端が接するだけなら重ならない）。
    let (_, _, third) = app
        .place(
            "member-b",
            json!({ "minutes": 20, "start": rfc3339(until) }),
        )
        .await;
    assert_eq!(third["outcome"], "placed");
    let listed = app.get("/permits").await;
    let keys: Vec<&str> = listed["permits"]
        .as_array()
        .expect("並び")
        .iter()
        .map(|p| p["key"].as_str().expect("key"))
        .collect();
    assert_eq!(keys, ["member-a", "member-b"]);
}

#[tokio::test]
async fn light_permits_join_one_other_key_and_look_at_load() {
    let app = App::new().await;
    let light = |load: Option<f64>| {
        let mut extra =
            json!({ "light": true, "kinds": ["cargo", "vitest"], "runs": 5, "per30": 5 });
        if let Some(load) = load {
            extra["load1"] = json!(load);
        }
        extra
    };
    // 1 つ目は load を見ない。
    let (_, _, first) = app.place("member-a", light(None)).await;
    assert_eq!(first["outcome"], "placed");
    assert_eq!(first["permit"]["kinds"], json!(["cargo", "vitest"]));
    assert_eq!(first["permit"]["runs"], 5);
    // 始まりの秒が同じにならないよう、1 秒先を名指す。
    let start = json!(rfc3339(secs_of(&first["permit"]["from"]) + 2));
    let with = |mut extra: Value| {
        extra["start"] = start.clone();
        extra
    };
    // 2 つ目: load が無ければ断る・線以上なら待たせる・線の下なら置く。
    let (status, _, _) = app.place("member-b", with(light(None))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, _, waits) = app.place("member-b", with(light(Some(20.0)))).await;
    assert_eq!(waits["outcome"], "load");
    assert_eq!(waits["holding"][0]["key"], "member-a");
    let (_, _, second) = app.place("member-b", with(light(Some(3.0)))).await;
    assert_eq!(second["outcome"], "placed");
    // 3 つ目と、重い割り当ては待たせる。
    let (_, _, third) = app.place("member-c", with(light(Some(3.0)))).await;
    assert_eq!(third["outcome"], "busy");
    assert_eq!(third["holding"].as_array().expect("並び").len(), 2);
    let (_, _, heavy) = app.place("member-d", with(json!({}))).await;
    assert_eq!(heavy["outcome"], "busy");
}

#[tokio::test]
async fn invalid_permits_are_refused() {
    let app = App::new().await;
    for extra in [
        json!({ "minutes": 0 }),
        json!({ "minutes": 61 }),
        json!({ "what": "a | b" }),
        json!({ "light": true }),
        json!({ "light": true, "kinds": ["image"] }),
        json!({ "light": true, "kinds": ["cargo"], "raw": true }),
        json!({ "runs": 3, "per30": 4 }),
        json!({ "start": rfc3339(unix_now() as i64 - 60) }),
        json!({ "start": rfc3339(unix_now() as i64 + 25 * 3600) }),
        json!({ "by": " " }),
    ] {
        let (status, kind, _) = app.place("member-a", extra.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}");
        assert_eq!(kind.as_deref(), Some("ValidationException"), "{extra}");
    }
    let (status, _, _) = app.place("member a", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(app.get("/permits").await["permits"], json!([]));
}

#[tokio::test]
async fn two_places_at_once_give_one_permit() {
    let app = App::new().await;
    let (a, b) = tokio::join!(
        app.place("member-a", json!({})),
        app.place("member-b", json!({}))
    );
    let mut outcomes = [
        a.2["outcome"].as_str().expect("字").to_owned(),
        b.2["outcome"].as_str().expect("字").to_owned(),
    ];
    outcomes.sort();
    assert_eq!(outcomes, ["busy", "placed"]);
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .expect("並び")
            .len(),
        1
    );
}

#[tokio::test]
async fn end_removes_only_a_started_permit_with_the_same_key_and_start() {
    let app = App::new().await;
    let (_, _, now_one) = app.place("member-a", json!({})).await;
    let from = secs_of(&now_one["permit"]["from"]);
    let later = from + 7200;
    app.place("member-a", json!({ "start": rfc3339(later) }))
        .await;
    let remove = |key: &'static str, at: i64, how: &'static str| {
        app.json(
            Method::POST,
            "/permits/remove",
            json!({ "key": key, "from": rfc3339(at), "how": how, "by": "devops-a" }),
        )
    };
    // Key が違う・始まりが違う・始まった割り当てへの cancel・先の割り当てへの end は、何も消さない。
    for (key, at, how) in [
        ("member-b", from, "end"),
        ("member-a", from + 1, "end"),
        ("member-a", from, "cancel"),
        ("member-a", later, "end"),
    ] {
        let (status, _, body) = remove(key, at, how).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["removed"], false, "{key} {at} {how}");
        let others = body["others"].as_array().expect("並び").len();
        assert_eq!(others, if key == "member-a" { 2 } else { 0 });
    }
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .expect("並び")
            .len(),
        2
    );

    let (_, _, ended) = remove("member-a", from, "end").await;
    assert_eq!(ended["removed"], true);
    assert_eq!(secs_of(&ended["permit"]["from"]), from);
    let (_, _, cancelled) = remove("member-a", later, "cancel").await;
    assert_eq!(cancelled["removed"], true);
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    // 打ち直しは、何も消さない。
    let (_, _, again) = remove("member-a", from, "end").await;
    assert_eq!(again["removed"], false);

    // 消した後は、同じ時刻に置ける。
    let (_, _, next) = app.place("member-b", json!({})).await;
    assert_eq!(next["outcome"], "placed");
}

// ---- 回 ----

impl App {
    /// 回を始める。`extra` の欄を、既定の頼み（cargo test・load 3）に重ねる。
    async fn begin(&self, id: &str, key: &str, extra: Value) -> Value {
        let mut body = json!({
            "id": id, "key": key, "project": "project-a", "role": "software-engineer",
            "kind": "cargo", "command": "cargo test", "worktree": "/work/tree-a",
            "repo": "/work/repo/.git", "dir": ".", "shape": "cargo test", "print": "print-1",
            "load1": 3.0, "carry": true, "pid": 4242, "pidStarted": "Thu Dec 31 12:00:00 2026",
            "lines": lines(), "by": "member"
        });
        for (name, value) in extra.as_object().expect("欄の表") {
            body[name] = value.clone();
        }
        let (status, _, body) = self.json(Method::POST, "/runs", body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// 回の終わりを記す（0 で終わった回）。
    async fn end(&self, id: &str, seconds: f64) -> Value {
        let (status, _, body) = self
            .json(
                Method::POST,
                &format!("/runs/{id}/end"),
                json!({ "seconds": seconds, "status": 0, "by": "member" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// 心拍を送る。
    async fn beat(&self, id: &str, body: Value) -> (StatusCode, Option<String>, Value) {
        self.json(Method::POST, &format!("/runs/{id}/beat"), body)
            .await
    }

    async fn running_ids(&self) -> Vec<String> {
        self.get("/runs").await["runs"]
            .as_array()
            .expect("並び")
            .iter()
            .map(|run| run["id"].as_str().expect("id").to_owned())
            .collect()
    }
}

#[tokio::test]
async fn a_run_without_a_permit_or_a_known_length_is_refused() {
    let app = App::new().await;
    let body = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(body["outcome"], "no");
    assert_eq!(body["refusal"]["code"], "noPermit");
    assert_eq!(body["refusal"]["reason"], "notShort");
    assert_eq!(body["refusal"]["short"], json!(["unknown"]));
    assert_eq!(body["refusal"]["wait"], false);
    assert_eq!(app.running_ids().await, Vec::<String>::new());
    // 判じる操作なので、線の値の組を覚える。
    assert_eq!(app.get("/lines").await["lines"], answered_lines());
}

#[tokio::test]
async fn a_run_in_the_own_permit_goes_and_holds_the_same_kind() {
    let app = App::new().await;
    let (_, _, placed) = app.place("member-a", json!({})).await;
    let body = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(body["outcome"], "go");
    assert_eq!(body["replayed"], false);
    assert_eq!(body["run"]["mode"], "permit");
    assert_eq!(body["run"]["permit"], placed["permit"]["id"]);
    assert_eq!(body["permit"]["id"], placed["permit"]["id"]);
    assert_eq!(app.running_ids().await, ["run-0001"]);

    // ほかの同じ種は待たせる（待てる断り）。種が違えば、本数では待たせない。
    let other = app.begin("run-0002", "member-b", json!({})).await;
    assert_eq!(other["outcome"], "no");
    assert_eq!(other["refusal"]["code"], "busy");
    assert_eq!(other["refusal"]["reason"], "busyKind");
    assert_eq!(other["refusal"]["wait"], true);
    assert_eq!(other["refusal"]["busyRuns"][0]["id"], "run-0001");
    let vitest = app
        .begin(
            "run-0003",
            "member-b",
            json!({ "kind": "vitest", "shape": "vitest run" }),
        )
        .await;
    assert_eq!(vitest["refusal"]["reason"], "notShort");

    // 終わりを記すと、流れている回から消え、次が始められる。
    let ended = app.end("run-0001", 12.5).await;
    assert_eq!(ended["ended"], true);
    assert_eq!(ended["run"]["seconds"], 12.5);
    assert_eq!(ended["run"]["endedHow"], "end");
    assert_eq!(app.running_ids().await, Vec::<String>::new());
    // 前の回が 0 で短く終わったので、割り当ての無い者も、同じ worktree・型・指紋なら短い物として流せる。
    let short = app.begin("run-0004", "member-b", json!({})).await;
    assert_eq!(short["outcome"], "go");
    assert_eq!(short["run"]["mode"], "short");
    assert_eq!(short["run"]["permit"], Value::Null);
}

impl App {
    /// 撮りを始める。`extra` の欄を、既定の頼み（共有の口 1 つ・load 3）に重ねる。
    async fn shot(&self, id: &str, key: &str, extra: Value) -> Value {
        let mut body = json!({
            "id": id, "key": key, "project": "project-a", "role": "software-engineer",
            "command": "roster chrome run --screenshot=a.png http://127.0.0.1:8803/",
            "worktree": "/work/project-a", "shape": "chrome 8803", "load1": 3.0,
            "pid": 4343, "pidStarted": "Thu Dec 31 12:00:00 2026", "lines": lines(), "by": "member"
        });
        for (name, value) in extra.as_object().expect("欄の表") {
            body[name] = value.clone();
        }
        let (status, _, body) = self.json(Method::POST, "/shots", body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

#[tokio::test]
async fn a_shot_outside_a_permit_is_a_short_run_of_kind_shot() {
    let app = App::new().await;
    // 前の回の長さを知らなくても、撮りは短い物として始まる（手で流す命令なら「長さを知らない」で断る）。
    let first = app.shot("shot-0001", "member-a", json!({})).await;
    assert_eq!(first["outcome"], "go", "{first}");
    assert_eq!(first["replayed"], false);
    assert_eq!(first["run"]["kind"], "shot");
    assert_eq!(first["run"]["mode"], "short");
    assert_eq!(first["run"]["shape"], "chrome 8803");
    assert_eq!(first["run"]["permit"], Value::Null);
    assert_eq!(app.running_ids().await, ["shot-0001"]);
    // 判じる操作なので、線の値の組を覚える。
    assert_eq!(app.get("/lines").await["lines"], answered_lines());
    // 同じ id の送り直しは、同じ回（2 度は数えない）。
    let again = app.shot("shot-0001", "member-a", json!({})).await;
    assert_eq!(
        (&again["outcome"], &again["replayed"]),
        (&json!("go"), &json!(true))
    );
    // 終わりと心拍は、ほかの回と同じ口。
    let (_, _, beat) = app.beat("shot-0001", json!({})).await;
    assert_eq!(beat["known"], true);
    assert_eq!(app.end("shot-0001", 4.0).await["ended"], true);
    assert_eq!(app.running_ids().await, Vec::<String>::new());

    // 短い物の数は、撮りと手で流す命令を合わせて数える: 撮り 2 つの後、3 つ目の短い物で線に届く。
    assert_eq!(
        app.shot("shot-0002", "member-a", json!({})).await["outcome"],
        "go"
    );
    app.end("shot-0002", 4.0).await;
    assert_eq!(
        app.shot("shot-0003", "member-a", json!({})).await["outcome"],
        "go"
    );
    app.end("shot-0003", 4.0).await;
    let fourth = app.shot("shot-0004", "member-a", json!({})).await;
    assert_eq!(fourth["outcome"], "no");
    assert_eq!(fourth["refusal"]["code"], "noPermit");
    assert_eq!(fourth["refusal"]["reason"], "notShort");
    assert_eq!(fourth["refusal"]["short"], json!(["count"]));
    assert_eq!(fourth["refusal"]["shortCount"], 3);
    assert_eq!(fourth["permit"], Value::Null);
    // ほかの Key は数えない。load が短い物の線以上なら、待てば流れる断り。
    let busy = app
        .shot("shot-0005", "member-b", json!({ "load1": 20.0 }))
        .await;
    assert_eq!(busy["refusal"]["code"], "busy");
    assert_eq!(busy["refusal"]["short"], json!(["load"]));
    assert_eq!(
        app.shot("shot-0006", "member-b", json!({})).await["outcome"],
        "go"
    );
}

#[tokio::test]
async fn a_shot_in_the_own_permit_ignores_kinds_and_does_not_use_up_runs() {
    let app = App::new().await;
    // 種が cargo だけ・回数 1 の割り当て。
    let (_, _, placed) = app
        .place("member-a", json!({ "kinds": ["cargo"], "runs": 1 }))
        .await;
    assert_eq!(placed["outcome"], "placed", "{placed}");
    let first = app.shot("shot-0001", "member-a", json!({})).await;
    assert_eq!(first["outcome"], "go", "{first}");
    assert_eq!(first["run"]["mode"], "permit");
    assert_eq!(first["permit"]["id"], placed["permit"]["id"]);
    app.end("shot-0001", 4.0).await;
    // 撮りは割り当ての回数に数えないので、撮りの後も、割り当ての内の命令が 1 回流せる。
    let run = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(run["outcome"], "go", "{run}");
    app.end("run-0001", 5.0).await;
    // 回数を使い切った後: 命令は断り（判じに使った自分の割り当てを返す）、撮りは通る。
    let spent = app.begin("run-0002", "member-a", json!({})).await;
    assert_eq!(spent["refusal"]["reason"], "runsSpent");
    assert_eq!(spent["permit"]["id"], placed["permit"]["id"]);
    assert_eq!(
        app.shot("shot-0002", "member-a", json!({})).await["outcome"],
        "go"
    );
    app.end("shot-0002", 4.0).await;
    // 割り当ての内でも、load が線以上なら始めない（判じに使った自分の割り当てを返す）。
    let over = app
        .shot("shot-0003", "member-a", json!({ "load1": 50.0 }))
        .await;
    assert_eq!(over["refusal"]["reason"], "loadLimit");
    assert_eq!(over["refusal"]["wait"], false);
    assert_eq!(over["permit"]["id"], placed["permit"]["id"]);
}

#[tokio::test]
async fn shots_in_light_permits_run_one_at_a_time() {
    let app = App::new().await;
    let light = json!({ "light": true, "kinds": ["cargo"], "load1": 3.0 });
    let (_, _, a) = app.place("member-a", light.clone()).await;
    assert_eq!(a["outcome"], "placed", "{a}");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (_, _, b) = app.place("member-b", light).await;
    assert_eq!(b["outcome"], "placed", "{b}");
    // 裏で動き続ける Chrome は、軽い割り当ての内では起こさない。
    let start = app
        .shot(
            "shot-0000",
            "member-a",
            json!({ "lightProblem": "roster chrome start" }),
        )
        .await;
    assert_eq!(start["refusal"]["reason"], "lightShape");
    assert_eq!(start["refusal"]["problem"], "roster chrome start");
    // 重なる間は、load が線以上なら待たせる。
    let loaded = app
        .shot("shot-0001", "member-a", json!({ "load1": 20.0 }))
        .await;
    assert_eq!(loaded["refusal"]["reason"], "lightLoad");
    assert_eq!(loaded["refusal"]["wait"], true);
    assert_eq!(loaded["refusal"]["partner"]["key"], "member-b");
    // 1 つ目は通り、相手の割り当ての撮りは、それが終わるまで待たせる。
    let first = app.shot("shot-0002", "member-a", json!({})).await;
    assert_eq!(first["outcome"], "go", "{first}");
    assert_eq!(first["run"]["light"], true);
    let second = app
        .shot("shot-0003", "member-b", json!({ "pid": 4444 }))
        .await;
    assert_eq!(second["refusal"]["reason"], "busyKind");
    assert_eq!(second["refusal"]["wait"], true);
    assert_eq!(second["refusal"]["busyRuns"][0]["id"], "shot-0002");
    // host が「居ない」と確かめた撮りは、判じの前に終わった回になる。
    let after = app
        .shot(
            "shot-0003",
            "member-b",
            json!({ "pid": 4444, "gone": [{
                "id": "shot-0002", "pid": 4343, "pidStarted": "Thu Dec 31 12:00:00 2026"
            }] }),
        )
        .await;
    assert_eq!(after["outcome"], "go", "{after}");
    // 軽い割り当てが 2 つ重なる間は、割り当ての外の撮りを流さない。
    let outside = app.shot("shot-0004", "member-c", json!({})).await;
    assert_eq!(outside["refusal"]["reason"], "lightPair");
}

#[tokio::test]
async fn a_shot_is_not_begun_while_manual_or_with_different_lines() {
    let app = App::new().await;
    assert_eq!(
        app.shot("shot-0001", "member-a", json!({})).await["outcome"],
        "go"
    );
    let mut other = lines();
    other["shortCount"] = json!(9);
    let body = json!({
        "id": "shot-0002", "key": "member-a", "project": "project-a",
        "command": "roster chrome run", "worktree": "/work/project-a", "shape": "chrome 8803",
        "load1": 3.0, "lines": other, "by": "member"
    });
    let (status, kind, _) = app.json(Method::POST, "/shots", body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(kind.as_deref(), Some("LinesMismatch"));
    app.manual(true).await;
    let mut same = body;
    same["lines"] = lines();
    let (status, kind, _) = app.json(Method::POST, "/shots", same).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(kind.as_deref(), Some("ManualMode"));
}

#[tokio::test]
async fn a_late_end_carries_the_time_the_run_ended() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    let begun = app.begin("run-0001", "member-a", json!({})).await;
    let at = secs_of(&begun["run"]["at"]);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    // 終わりを遅れて送る時は、終わった時刻を添える。今より後の時刻は今に、始まりより前の時刻は始まりにする。
    let end = |id: &'static str, ended: i64| {
        let app = &app;
        async move {
            let (status, _, body) = app
                .json(
                    Method::POST,
                    &format!("/runs/{id}/end"),
                    json!({ "seconds": 1.0, "status": 0, "ended": rfc3339(ended), "by": "member" }),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }
    };
    let late = end("run-0001", at + 1).await;
    assert_eq!(late["ended"], true);
    assert_eq!(secs_of(&late["run"]["ended"]), at + 1);
    app.begin("run-0002", "member-a", json!({})).await;
    let future = end("run-0002", at + 86_400).await;
    assert!(secs_of(&future["run"]["ended"]) <= secs_of(&future["now"]));
    let third = app.begin("run-0003", "member-a", json!({})).await;
    let early = end("run-0003", at - 3600).await;
    assert_eq!(
        secs_of(&early["run"]["ended"]),
        secs_of(&third["run"]["at"])
    );
}

#[tokio::test]
async fn short_runs_are_counted_across_kinds_in_the_window() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    app.begin("run-0001", "member-a", json!({})).await;
    app.end("run-0001", 10.0).await;
    for n in 2..=4 {
        let id = format!("run-000{n}");
        let body = app.begin(&id, "member-b", json!({})).await;
        assert_eq!(body["outcome"], "go", "{body}");
        app.end(&id, 10.0).await;
    }
    let fourth = app.begin("run-0005", "member-b", json!({})).await;
    assert_eq!(fourth["outcome"], "no");
    assert_eq!(fourth["refusal"]["code"], "noPermit");
    assert_eq!(fourth["refusal"]["short"], json!(["count"]));
    assert_eq!(fourth["refusal"]["shortCount"], 3);
    // 60 秒以上かかった回が在れば、その後は短い物でない。
    app.begin("run-0006", "member-a", json!({})).await;
    app.end("run-0006", 61.0).await;
    let long = app.begin("run-0007", "member-c", json!({})).await;
    assert_eq!(long["refusal"]["short"], json!(["long"]));
}

#[tokio::test]
async fn the_same_id_sent_again_is_the_same_run() {
    let app = App::new().await;
    app.place("member-a", json!({ "runs": 1 })).await;
    let first = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(first["outcome"], "go");
    // 送り直しは、前に記した回を返し、割り当ての回数に 2 度は数えない。
    let again = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(again["outcome"], "go");
    assert_eq!(again["replayed"], true);
    assert_eq!(again["run"]["at"], first["run"]["at"]);
    app.end("run-0001", 5.0).await;
    // 覚えた線の値の組が替わった後も、送り直しは前の回を受け取れる（違う組の新しい回は 409）。
    let mut other = lines();
    other["shortLoad"] = json!(25);
    let (status, _, _) = app
        .json(
            Method::PUT,
            "/lines",
            json!({ "lines": other.clone(), "by": "devops-a" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let replay = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(replay["replayed"], true);
    let (status, _, _) = app
        .json(
            Method::PUT,
            "/lines",
            json!({ "lines": lines(), "by": "devops-a" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // 別の id は 2 回目なので、回数（1）を使い切っている。
    let second = app.begin("run-0002", "member-a", json!({})).await;
    assert_eq!(second["refusal"]["code"], "spent");
    assert_eq!(second["refusal"]["reason"], "runsSpent");
    assert_eq!(second["refusal"]["total"], 1);
    assert_eq!(second["refusal"]["limit"], 1);
    // ほかの Key が同じ id を使うのは誤り。
    let mut body = json!({
        "id": "run-0001", "key": "member-b", "project": "project-a", "kind": "cargo",
        "command": "cargo test", "worktree": "/work/tree-a", "dir": ".", "shape": "cargo test",
        "print": "print-1", "load1": 3.0, "lines": lines(), "by": "member"
    });
    let (status, kind, _) = app.json(Method::POST, "/runs", body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(kind.as_deref(), Some("ValidationException"));
    // id の形の誤り・数でない load も 400。
    body["id"] = json!("短い");
    let (status, _, _) = app.json(Method::POST, "/runs", body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    body["id"] = json!("run-0009");
    body["load1"] = json!(-1.0);
    let (status, _, _) = app.json(Method::POST, "/runs", body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // 種 shot の回は BeginRun で始めない（撮りは BeginShot。local-91）。
    body["load1"] = json!(3.0);
    body["key"] = json!("member-a");
    body["id"] = json!("run-0010");
    body["kind"] = json!("shot");
    let (status, _, _) = app.json(Method::POST, "/runs", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn two_begins_at_once_start_one_run() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    let (one, two) = tokio::join!(
        app.begin("run-0001", "member-a", json!({})),
        app.begin("run-0002", "member-a", json!({})),
    );
    let outcomes = [one["outcome"].clone(), two["outcome"].clone()];
    assert!(outcomes.contains(&json!("go")), "{outcomes:?}");
    assert!(outcomes.contains(&json!("no")), "{outcomes:?}");
    assert_eq!(app.running_ids().await.len(), 1);
}

#[tokio::test]
async fn a_run_the_host_found_gone_no_longer_holds_the_kind() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    app.begin("run-0001", "member-a", json!({})).await;
    let held = app.begin("run-0002", "member-a", json!({})).await;
    assert_eq!(held["refusal"]["reason"], "busyKind");
    // 記録の pid と合わない知らせでは、片付けない（古い一覧・pid の使い回し）。
    let wrong = app
        .begin(
            "run-0002",
            "member-a",
            json!({ "gone": [{ "id": "run-0001", "pid": 9999 }] }),
        )
        .await;
    assert_eq!(wrong["refusal"]["reason"], "busyKind");
    // host が、終わりの知らせの無い回の process が居ないと確かめて添える。
    let gone = json!({ "gone": [{ "id": "run-0001", "pid": 4242, "pidStarted": "Thu Dec 31 12:00:00 2026" }] });
    let next = app.begin("run-0002", "member-a", gone.clone()).await;
    assert_eq!(next["outcome"], "go");
    assert_eq!(app.running_ids().await, ["run-0002"]);
    // 居なくなった回は、終わりを後から記せない（長さの覚えにもならない）。
    let late = app.end("run-0001", 3.0).await;
    assert_eq!(late["ended"], false);
    assert_eq!(late["run"]["endedHow"], "gone");
    // host の ps に見えた、記録に無い同じ種の process も数える。
    app.end("run-0002", 5.0).await;
    let seen = app
        .begin(
            "run-0003",
            "member-a",
            json!({ "processes": [{ "pid": 777 }] }),
        )
        .await;
    assert_eq!(seen["refusal"]["reason"], "busyKind");
    assert_eq!(seen["refusal"]["busyPids"], json!([777]));
}

#[tokio::test]
async fn a_call_with_different_lines_cannot_begin_a_run() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    let mut other = lines();
    other["shortLoad"] = json!(25);
    let (status, kind, _) = app
        .json(
            Method::POST,
            "/runs",
            json!({
                "id": "run-0001", "key": "member-a", "project": "project-a", "kind": "cargo",
                "command": "cargo test", "worktree": "/work/tree-a", "dir": ".",
                "shape": "cargo test", "print": "print-1", "load1": 3.0, "lines": other,
                "by": "member"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(kind.as_deref(), Some("LinesMismatch"));
    assert_eq!(app.running_ids().await, Vec::<String>::new());
}

#[tokio::test]
async fn a_beat_is_known_only_while_the_run_is_open() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    app.begin("run-0001", "member-a", json!({})).await;
    let beat = |id: &'static str, body: Value| app.beat(id, body);
    let (status, _, body) = beat("run-0001", json!({ "idle": true, "load1": 90.0 })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["known"], true);
    // 重い割り当ての回は、load では止めない。
    assert_eq!(body["stop"], false);
    let listed = app.get("/runs").await;
    assert_eq!(listed["runs"][0]["idle"], true);
    assert!(listed["runs"][0]["beat"].is_string());
    // 知らない id・終わった回。
    let (_, _, unknown) = beat("run-9999", json!({})).await;
    assert_eq!(unknown["known"], false);
    app.end("run-0001", 5.0).await;
    let (_, _, after) = beat("run-0001", json!({})).await;
    assert_eq!(after["known"], false);
}

#[tokio::test]
async fn a_beat_stops_the_later_light_permit_when_load_is_over_the_line() {
    let app = App::new().await;
    let light = json!({ "light": true, "kinds": ["cargo"], "load1": 3.0 });
    let (_, _, first) = app.place("member-b", light.clone()).await;
    assert_eq!(first["outcome"], "placed");
    // 先の割り当ての始まりを 10 秒前へずらす（同じ秒に始まる軽い割り当ては重ねられないため）。
    sqlx::query("update permits set from_at = from_at - 10")
        .execute(app.db.write())
        .await
        .expect("行を書き替える");
    let (_, _, second) = app.place("member-a", light).await;
    assert_eq!(second["outcome"], "placed", "{second}");
    let theirs = app
        .begin(
            "run-0001",
            "member-b",
            json!({ "worktree": "/work/tree-b", "target": "/work/tree-b/target" }),
        )
        .await;
    assert_eq!(theirs["outcome"], "go", "{theirs}");
    // 重なる 2 つの割り当てで、同じ種を 1 本ずつ流せる。
    let mine = app
        .begin(
            "run-0002",
            "member-a",
            json!({ "target": "/work/tree-a/target" }),
        )
        .await;
    assert_eq!(mine["outcome"], "go", "{mine}");
    assert_eq!(mine["run"]["light"], true);
    let beat = |id: &'static str, load1: f64| app.beat(id, json!({ "load1": load1 }));
    // 線（40）を越えたら、後から始まった割り当ての回だけを止める。
    let (_, _, later) = beat("run-0002", 40.5).await;
    assert_eq!(later["stop"], true);
    assert_eq!(later["partner"]["key"], "member-b");
    let (_, _, earlier) = beat("run-0001", 40.5).await;
    assert_eq!(earlier["stop"], false);
    let (_, _, calm) = beat("run-0002", 40.0).await;
    assert_eq!(calm["stop"], false);
    // 相手の割り当ての回が使った worktree では、流さない。
    let clash = app
        .begin(
            "run-0003",
            "member-a",
            json!({ "worktree": "/work/tree-b", "target": "/work/tree-a/target" }),
        )
        .await;
    assert_eq!(clash["refusal"]["reason"], "lightClash");
    assert_eq!(clash["refusal"]["clash"]["id"], "run-0001");
    assert_eq!(clash["refusal"]["sameWorktree"], true);
    // 自分の割り当てを消した後も、回が流れている間は、相手の割り当てが効いていれば止める。
    let from = secs_of(&second["permit"]["from"]);
    let (_, _, removed) = app
        .json(
            Method::POST,
            "/permits/remove",
            json!({ "key": "member-a", "from": rfc3339(from), "how": "end", "by": "devops-a" }),
        )
        .await;
    assert_eq!(removed["removed"], true);
    let (_, _, after) = beat("run-0002", 40.5).await;
    assert_eq!(after["stop"], true);
    assert_eq!(after["partner"]["key"], "member-b");
}

#[tokio::test]
async fn gone_runs_can_be_reported_without_beginning_a_run() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    app.begin("run-0001", "member-a", json!({})).await;
    let report = |gone: Value| {
        app.json(
            Method::POST,
            "/runs/gone",
            json!({ "gone": gone, "by": "patrol" }),
        )
    };
    let started = "Thu Dec 31 12:00:00 2026";
    // 記録の pid・その始まった時刻と合わない知らせ、知らない id では、何も替えない（誤りにもしない）。
    let (status, _, wrong) = report(json!([
        { "id": "run-0001", "pid": 9999 },
        { "id": "run-0001", "pid": 4242, "pidStarted": "Thu Dec 31 12:00:01 2026" },
        { "id": "run-9999", "pid": 4242 },
    ]))
    .await;
    assert_eq!(status, StatusCode::OK, "{wrong}");
    assert_eq!(wrong["ended"], json!([]));
    assert_eq!(wrong["cleared"], json!([]));
    assert_eq!(app.running_ids().await, ["run-0001"]);
    // 合う知らせで、終わりの無い回が終わった回になる（同じ種の次の回が始められる）。
    let (_, _, done) =
        report(json!([{ "id": "run-0001", "pid": 4242, "pidStarted": started }])).await;
    assert_eq!(done["ended"], json!(["run-0001"]));
    assert_eq!(done["cleared"], json!([]));
    assert!(app.running_ids().await.is_empty());
    let late = app.end("run-0001", 3.0).await;
    assert_eq!(late["ended"], false);
    assert_eq!(late["run"]["endedHow"], "gone");
    // もう片付いた回を送り直しても、何も替えない。
    let (_, _, again) =
        report(json!([{ "id": "run-0001", "pid": 4242, "pidStarted": started }])).await;
    assert_eq!(again["ended"], json!([]));
    // 止めきれなかった process の印が残る回は、その印を外す。
    assert_eq!(
        app.begin("run-0002", "member-a", json!({})).await["outcome"],
        "go"
    );
    app.json(
        Method::POST,
        "/runs/run-0002/end",
        json!({ "seconds": 300.0, "stuck": true, "by": "member" }),
    )
    .await;
    assert_eq!(app.running_ids().await, ["run-0002"]);
    let (_, _, cleared) =
        report(json!([{ "id": "run-0002", "pid": 4242, "pidStarted": started }])).await;
    assert_eq!(cleared["ended"], json!([]));
    assert_eq!(cleared["cleared"], json!(["run-0002"]));
    assert!(app.running_ids().await.is_empty());
}

#[tokio::test]
async fn a_gone_report_needs_one_to_two_hundred_runs() {
    let app = App::new().await;
    let report = |gone: Value| {
        app.json(
            Method::POST,
            "/runs/gone",
            json!({ "gone": gone, "by": "patrol" }),
        )
    };
    let (status, kind, _) = report(json!([])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(kind.as_deref(), Some("ValidationException"));
    let many: Vec<Value> = (0..201)
        .map(|n| json!({ "id": format!("run-{n:04}") }))
        .collect();
    let (status, kind, _) = report(json!(many)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(kind.as_deref(), Some("ValidationException"));
    let (status, _, ok) = report(json!(many[..200])).await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    // 回の id の形でない物は断る。
    let (status, _, _) = report(json!([{ "id": "x" }])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn an_end_is_written_once_and_a_stuck_mark_can_be_cleared() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    app.begin("run-0001", "member-a", json!({})).await;
    let end = |body: Value| app.json(Method::POST, "/runs/run-0001/end", body);
    let (_, _, first) = end(json!({
        "seconds": 300.0, "signal": "SIGTERM", "stopped": "5 分を越えた", "stuck": true,
        "by": "member"
    }))
    .await;
    assert_eq!(first["ended"], true);
    assert_eq!(first["run"]["stuck"], true);
    // 止めきれなかった process が居る間は、流れている回に数える。
    assert_eq!(app.running_ids().await, ["run-0001"]);
    let held = app.begin("run-0002", "member-a", json!({})).await;
    assert_eq!(held["refusal"]["reason"], "busyKind");
    // 終わりは書き替えない。居なくなった知らせ（stuck: false）だけを受ける。
    let (_, _, again) =
        end(json!({ "seconds": 1.0, "status": 0, "stuck": false, "by": "member" })).await;
    assert_eq!(again["ended"], false);
    assert_eq!(again["run"]["seconds"], 300.0);
    assert_eq!(again["run"]["stuck"], false);
    assert_eq!(app.running_ids().await, Vec::<String>::new());
    // 印の残る回は、host が「残りが居ない」と確かめて gone に並べても外せる。
    app.begin("run-0003", "member-a", json!({})).await;
    let (_, _, stuck) = app
        .json(
            Method::POST,
            "/runs/run-0003/end",
            json!({ "seconds": 300.0, "stuck": true, "by": "member" }),
        )
        .await;
    assert_eq!(stuck["run"]["stuck"], true);
    let freed = app
        .begin(
            "run-0004",
            "member-a",
            json!({ "gone": [{ "id": "run-0003", "pid": 4242, "pidStarted": "Thu Dec 31 12:00:00 2026" }] }),
        )
        .await;
    assert_eq!(freed["outcome"], "go", "{freed}");
    assert_eq!(app.running_ids().await, ["run-0004"]);
    // 知らない id。
    let (status, _, unknown) = app
        .json(
            Method::POST,
            "/runs/run-9999/end",
            json!({ "seconds": 1.0, "by": "member" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unknown["ended"], false);
    assert_eq!(unknown["run"], Value::Null);
}

// ---- 流れている回が在る間は、割り当てを空けない ----

impl App {
    /// 割り当てと回を、`minutes` 分だけ過去へずらす（時刻を進めた事にする）。
    async fn age(&self, minutes: i64) {
        sqlx::query("update permits set from_at = from_at - ?, until_at = until_at - ?")
            .bind(minutes * 60)
            .bind(minutes * 60)
            .execute(self.db.write())
            .await
            .expect("割り当てをずらす");
        sqlx::query("update runs set at_ms = at_ms - ?")
            .bind(minutes * 60_000)
            .execute(self.db.write())
            .await
            .expect("回をずらす");
    }
}

#[tokio::test]
async fn a_permit_past_its_until_is_held_while_its_run_flows() {
    let app = App::new().await;
    let (_, _, placed) = app.place("member-a", json!({})).await;
    let begun = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(begun["outcome"], "go");
    // 40 分たった: 30 分の割り当てはいつまでを過ぎたが、回がまだ流れている。
    app.age(40).await;
    let listed = app.get("/permits").await;
    assert_eq!(listed["permits"][0]["id"], placed["permit"]["id"]);
    // 空けない時刻は、回の始まり + 回の長さの上限（重い割り当ての回は 60 分）。
    let held_until = secs_of(&listed["permits"][0]["heldUntil"]);
    let at = secs_of(&app.get("/runs").await["runs"][0]["at"]);
    assert_eq!(held_until, at + 3600);
    // ほかの割り当ては置けず、空く始まりは、空けない時刻。
    let (_, _, waits) = app.place("member-b", json!({})).await;
    assert_eq!(waits["outcome"], "busy");
    assert_eq!(waits["holding"][0]["id"], placed["permit"]["id"]);
    assert_eq!(secs_of(&waits["free"]), held_until);
    // いつまでを過ぎた割り当てでは、新しい回は始めない（自分の割り当てと読まない）。
    app.end("run-0001", 2400.0).await;
    let late = app.begin("run-0002", "member-a", json!({})).await;
    assert_eq!(late["outcome"], "no");
    assert_eq!(late["refusal"]["code"], "noPermit");
    // 回が終わったので、空いている。
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    let (_, _, next) = app.place("member-b", json!({})).await;
    assert_eq!(next["outcome"], "placed");
    assert_eq!(app.get("/notices").await["notices"], json!([]));
}

#[tokio::test]
async fn reporting_a_gone_run_frees_the_permit_it_held() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    let begun = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(begun["outcome"], "go");
    // 40 分たった: いつまでを過ぎたが、終わりの知らせの無い回が割り当てを空けない。
    app.age(40).await;
    let (_, _, waits) = app.place("member-b", json!({})).await;
    assert_eq!(waits["outcome"], "busy");
    // host が「居ない」と確かめた回を片付けると、回を始めなくても割り当てが空く。
    let (status, _, done) = app
        .json(
            Method::POST,
            "/runs/gone",
            json!({
                "gone": [{ "id": "run-0001", "pid": 4242, "pidStarted": "Thu Dec 31 12:00:00 2026" }],
                "by": "patrol",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["ended"], json!(["run-0001"]));
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    let (_, _, next) = app.place("member-b", json!({})).await;
    assert_eq!(next["outcome"], "placed", "{next}");
}

#[tokio::test]
async fn a_flowing_run_does_not_hold_its_permit_before_the_until() {
    let app = App::new().await;
    let (_, _, placed) = app.place("member-a", json!({})).await;
    let begun = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(begun["outcome"], "go");
    // いつまでの前: 回が流れていても、空けない時刻は付かない（いつまでで空くと読む）。
    let listed = app.get("/permits").await;
    assert!(listed["permits"][0].get("heldUntil").is_none(), "{listed}");
    // いつまでの直後に続けて置く割り当ては、置ける（回が流れているだけで断らない）。
    let until = secs_of(&placed["permit"]["until"]);
    let (_, _, next) = app
        .place(
            "member-b",
            json!({ "minutes": 20, "start": rfc3339(until) }),
        )
        .await;
    assert_eq!(next["outcome"], "placed", "{next}");
}

#[tokio::test]
async fn a_built_cargo_run_does_not_hold_its_permit_past_the_until() {
    let app = App::new().await;
    app.place("member-a", json!({})).await;
    app.begin(
        "run-0001",
        "member-a",
        json!({ "command": "cargo run", "shape": "cargo run" }),
    )
    .await;
    // 組み終えて、自分の binary を流しているだけになった（起こしたままの server）。
    let (status, _, _) = app.beat("run-0001", json!({ "idle": true })).await;
    assert_eq!(status, StatusCode::OK);
    // 40 分たった: いつまでを過ぎ、回は終わっていないが、割り当ては空く。
    app.age(40).await;
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    let (_, _, next) = app.place("member-b", json!({})).await;
    assert_eq!(next["outcome"], "placed", "{next}");
    // 上限（60 分）を越えても、知らせにしない。
    app.age(30).await;
    assert_eq!(app.get("/notices").await["notices"], json!([]));
}

#[tokio::test]
async fn a_run_over_its_cap_frees_the_permit_and_leaves_one_notice() {
    let app = App::new().await;
    let (_, _, placed) = app.place("member-a", json!({})).await;
    app.begin("run-0001", "member-a", json!({})).await;
    // 61 分たった: 回の長さの上限（60 分）を越えた。
    app.age(61).await;
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    let (_, _, next) = app.place("member-b", json!({})).await;
    assert_eq!(next["outcome"], "placed");
    let notices = app.get("/notices").await;
    let list = notices["notices"].as_array().expect("並び");
    assert_eq!(list.len(), 1, "{notices}");
    assert_eq!(list[0]["kind"], "runOverCap");
    assert_eq!(list[0]["key"], "member-a");
    assert_eq!(list[0]["run"]["id"], "run-0001");
    assert_eq!(list[0]["permit"]["id"], placed["permit"]["id"]);
    // 同じ回の知らせは 1 度だけ。
    app.place("member-c", json!({})).await;
    app.begin("run-0002", "member-c", json!({ "kind": "vitest" }))
        .await;
    assert_eq!(
        app.get("/notices").await["notices"]
            .as_array()
            .expect("並び")
            .len(),
        1
    );
    // 受け取ると、一覧から消える。2 度目は何もしない。
    let id = list[0]["id"].as_i64().expect("番号");
    let uri = format!("/notices/{id}/take");
    let take = || app.json(Method::POST, &uri, json!({ "by": "devops-a" }));
    let (status, _, first) = take().await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["taken"], true);
    let (_, _, again) = take().await;
    assert_eq!(again["taken"], false);
    assert_eq!(app.get("/notices").await["notices"], json!([]));
}

#[tokio::test]
async fn a_held_permit_can_be_ended() {
    let app = App::new().await;
    let (_, _, placed) = app.place("member-a", json!({})).await;
    app.begin("run-0001", "member-a", json!({})).await;
    app.age(40).await;
    let from = secs_of(&placed["permit"]["from"]) - 40 * 60;
    let (_, _, removed) = app
        .json(
            Method::POST,
            "/permits/remove",
            json!({ "key": "member-a", "from": rfc3339(from), "how": "end", "by": "devops-a" }),
        )
        .await;
    assert_eq!(removed["removed"], true, "{removed}");
    assert_eq!(app.get("/permits").await["permits"], json!([]));
}

#[tokio::test]
async fn a_light_run_holds_its_permit_for_five_minutes() {
    let app = App::new().await;
    let light = json!({ "light": true, "kinds": ["cargo"], "minutes": 1 });
    app.place("member-a", light).await;
    let begun = app
        .begin(
            "run-0001",
            "member-a",
            json!({ "target": "/work/tree-a/target" }),
        )
        .await;
    assert_eq!(begun["outcome"], "go", "{begun}");
    // 3 分たった: 1 分の割り当ては過ぎたが、軽い回の上限（5 分）の内。
    app.age(3).await;
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .expect("並び")
            .len(),
        1
    );
    // 6 分たった: 上限を越えたので空く。
    app.age(3).await;
    assert_eq!(app.get("/permits").await["permits"], json!([]));
}

#[tokio::test]
async fn a_run_in_the_next_permit_waits_while_the_one_before_is_held() {
    let app = App::new().await;
    // 隣り合わせの割り当て: 前（member-a。今から 30 分）と、後（member-b。30 分後から 30 分）。
    let (_, _, first) = app.place("member-a", json!({})).await;
    let next = secs_of(&first["permit"]["until"]);
    let (_, _, second) = app
        .place("member-b", json!({ "start": rfc3339(next) }))
        .await;
    assert_eq!(second["outcome"], "placed", "{second}");
    let begun = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(begun["outcome"], "go");
    // 31 分たった: 前の割り当てはいつまでを過ぎたが、回が流れていて空いていない。後の割り当ては始まっている。
    app.age(31).await;
    let other = json!({
        "kind": "vitest", "command": "npx vitest run", "shape": "vitest run",
        "worktree": "/work/tree-b"
    });
    let held = app.begin("run-0002", "member-b", other.clone()).await;
    assert_eq!(held["outcome"], "no", "{held}");
    assert_eq!(held["refusal"]["reason"], "heldOver");
    assert_eq!(held["refusal"]["code"], "busy");
    assert_eq!(held["refusal"]["wait"], true);
    assert_eq!(held["refusal"]["partner"]["key"], "member-a");
    assert!(held["refusal"]["until"].is_string());
    // 前の回が終われば、後の割り当ての回が始まる。
    app.end("run-0001", 1900.0).await;
    let go = app.begin("run-0003", "member-b", other).await;
    assert_eq!(go["outcome"], "go", "{go}");
}

// ---- 頼みの列 ----

impl App {
    /// 計測が新しく、load が低い（3.5）物。
    async fn with_fresh_metrics() -> (App, FakeMetrics) {
        let at = unix_now();
        let fake = FakeMetrics::start(move |ask| full(ask, at, at)).await;
        let app = App::with_metrics(Metrics::new(&fake.api)).await;
        (app, fake)
    }

    /// 割り当てを頼む（聞き直す）。`extra` の欄を、既定の頼み（範囲の内: 軽い cargo・20 分）に重ねる。
    async fn ask(&self, id: &str, key: &str, extra: Value) -> Value {
        let mut body = json!({
            "id": id, "key": key, "project": "project-a", "what": "cargo test（debug）",
            "minutes": 20, "light": true, "kinds": ["cargo"], "lines": lines(), "by": "member"
        });
        for (name, value) in extra.as_object().expect("欄の表") {
            body[name] = value.clone();
        }
        let (status, _, answer) = self.json(Method::POST, "/asks", body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer
    }

    async fn auto(&self, on: bool) {
        let (status, _, answer) = self
            .json(Method::PUT, "/auto", json!({ "on": on, "by": "devops-a" }))
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["auto"], on);
    }

    /// 待っている頼みの id（頼んだ順）。
    async fn waiting_ids(&self) -> Vec<String> {
        self.get("/asks").await["asks"]
            .as_array()
            .expect("頼みの並び")
            .iter()
            .map(|ask| ask["id"].as_str().expect("id").to_owned())
            .collect()
    }

    /// 頼みを、`seconds` 秒だけ過去へずらす（時刻を進めた事にする）。
    async fn age_asks(&self, seconds: i64) {
        sqlx::query(
            "update asks set seen_ms = seen_ms - ?, asked_ms = asked_ms - ?,
               placed_ms = placed_ms - ?",
        )
        .bind(seconds * 1000)
        .bind(seconds * 1000)
        .bind(seconds * 1000)
        .execute(self.db.write())
        .await
        .expect("頼みをずらす");
    }
}

#[tokio::test]
async fn auto_is_off_at_first_and_asks_go_to_the_keeper() {
    let (app, _fake) = App::with_fresh_metrics().await;
    let scope = app.get("/scope").await;
    assert_eq!(scope["auto"], false);
    assert_eq!(scope["scope"]["maxMinutes"], 20);
    assert_eq!(
        scope["scope"]["kinds"],
        json!(["cargo", "vitest", "playwright"])
    );
    // 自動を止めている間は、範囲の内の頼みも、環境の受け持ちの判じに回す。割り当ては置かない。
    let asked = app.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(asked["outcome"], "keeper");
    assert_eq!(asked["ask"]["hold"], "autoOff");
    assert_eq!(asked["ahead"], 0);
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    assert_eq!(app.waiting_ids().await, ["ask-0001"]);
}

#[tokio::test]
async fn an_ask_inside_the_scope_is_placed_when_auto_is_on() {
    let (app, _fake) = App::with_fresh_metrics().await;
    app.auto(true).await;
    let asked = app.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(asked["outcome"], "placed", "{asked}");
    let permit = &asked["permit"];
    assert_eq!(permit["key"], "member-a");
    assert_eq!(permit["light"], true);
    assert_eq!(permit["kinds"], json!(["cargo"]));
    // 回数は、頼みに無ければ範囲の上限。長さは頼みのまま。
    assert_eq!(permit["runs"], 5);
    assert_eq!(permit["per30"], 5);
    assert_eq!(
        secs_of(&permit["until"]) - secs_of(&permit["from"]),
        20 * 60
    );
    assert_eq!(asked["ask"]["auto"], true);
    assert_eq!(asked["ask"]["load1"], 3.5);
    // 答えが届かなくても、同じ id で聞き直せば、同じ割り当てが見える（2 つは置かない）。
    let again = app.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(again["outcome"], "placed");
    assert_eq!(again["permit"]["id"], permit["id"]);
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(app.waiting_ids().await, Vec::<String>::new());
    // 置いた割り当ての内で、回を始められる。
    let begun = app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(begun["outcome"], "go", "{begun}");
    // 別の Key の id は使えない。
    let (status, _, _) = app
        .json(
            Method::POST,
            "/asks",
            json!({
                "id": "ask-0001", "key": "member-b", "project": "project-a", "what": "cargo test",
                "minutes": 20, "light": true, "kinds": ["cargo"], "lines": lines(), "by": "member"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn asks_wait_in_order_and_only_the_head_is_placed() {
    let (app, _fake) = App::with_fresh_metrics().await;
    app.auto(true).await;
    // 軽い割り当ては 2 つまで重なる。3 つ目は列で待つ。
    // （始まりの秒が同じ割り当てとは重ねないので、試験では 1 分ずらす。）
    assert_eq!(
        app.ask("ask-0001", "member-a", json!({})).await["outcome"],
        "placed"
    );
    app.age(1).await;
    assert_eq!(
        app.ask("ask-0002", "member-b", json!({})).await["outcome"],
        "placed"
    );
    app.age(1).await;
    let third = app.ask("ask-0003", "member-c", json!({})).await;
    assert_eq!(third["outcome"], "waiting");
    assert_eq!(third["ask"]["hold"], "busy");
    assert_eq!(third["ahead"], 0);
    assert_eq!(third["holding"].as_array().map(Vec::len), Some(2));
    assert!(third["free"].is_string());
    // 後ろの頼みは、頭を追い越さない。
    let fourth = app.ask("ask-0004", "member-d", json!({})).await;
    assert_eq!(fourth["outcome"], "waiting");
    assert_eq!(fourth["ask"]["hold"], "notHead");
    assert_eq!(fourth["ahead"], 1);
    assert_eq!(app.waiting_ids().await, ["ask-0003", "ask-0004"]);
    // 前の割り当てが返ると、聞き直した頭に置く。後ろはまだ待つ。
    let from = secs_of(&app.ask("ask-0001", "member-a", json!({})).await["permit"]["from"]);
    let (_, _, removed) = app
        .json(
            Method::POST,
            "/permits/remove",
            json!({ "key": "member-a", "from": rfc3339(from), "how": "end", "by": "devops-a" }),
        )
        .await;
    assert_eq!(removed["removed"], true);
    assert_eq!(
        app.ask("ask-0004", "member-d", json!({})).await["ask"]["hold"],
        "notHead"
    );
    assert_eq!(
        app.ask("ask-0003", "member-c", json!({})).await["outcome"],
        "placed"
    );
    assert_eq!(app.waiting_ids().await, ["ask-0004"]);
    // 頭になった頼みを取り下げると、列から外れる。
    let (_, _, gone) = app
        .json(
            Method::POST,
            "/asks/ask-0004/withdraw",
            json!({ "by": "member" }),
        )
        .await;
    assert_eq!(gone["withdrawn"], true);
    assert_eq!(gone["ask"]["state"], "withdrawn");
    assert_eq!(app.waiting_ids().await, Vec::<String>::new());
    // 閉じた頼みの id で聞き直すと、閉じていると返す。
    assert_eq!(
        app.ask("ask-0004", "member-d", json!({})).await["outcome"],
        "closed"
    );
}

#[tokio::test]
async fn an_ask_outside_the_scope_waits_for_the_keeper() {
    let (app, _fake) = App::with_fresh_metrics().await;
    app.auto(true).await;
    // 範囲の外: 軽い形でない・種が範囲に無い・長さが上限を越える。
    let heavy = app
        .ask(
            "ask-0001",
            "member-a",
            json!({ "light": false, "kinds": ["image"], "minutes": 30, "what": "image の build" }),
        )
        .await;
    assert_eq!(heavy["outcome"], "keeper");
    assert_eq!(heavy["ask"]["hold"], "outside");
    assert_eq!(
        heavy["ask"]["outside"],
        json!(["notLight", "kind", "minutes"])
    );
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    // 受け持ちの判じを待つ頼みは、聞きに来なくても列に残る（30 秒では外れない）。
    app.age_asks(40).await;
    assert_eq!(app.waiting_ids().await, ["ask-0001"]);
    // 受け持ちが、その頼みに手で割り当てると、列から外れる。
    let (_, _, placed) = app
        .place(
            "member-a",
            json!({ "kinds": ["image"], "askId": "ask-0001", "what": "image の build" }),
        )
        .await;
    assert_eq!(placed["outcome"], "placed");
    assert_eq!(app.waiting_ids().await, Vec::<String>::new());
    let seen = app.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(seen["outcome"], "placed");
    assert_eq!(seen["permit"]["id"], placed["permit"]["id"]);
    assert_eq!(seen["ask"]["auto"], false);
    // 新しい頼みは列の頭になるが、受け持ちの置いた割り当てと重なるので待つ。
    let next = app.ask("ask-0003", "member-b", json!({})).await;
    assert_eq!(next["outcome"], "waiting");
    assert_eq!(next["ask"]["hold"], "busy");
    // 聞きに来なくなった範囲の内の頼みは、30 秒で外れる（知らせは控えない）。
    app.age_asks(40).await;
    let back = app.ask("ask-0003", "member-b", json!({})).await;
    assert_eq!(back["outcome"], "closed");
    assert_eq!(back["ask"]["state"], "expired");
    assert_eq!(app.get("/notices").await["notices"], json!([]));
}

#[tokio::test]
async fn a_keeper_ask_does_not_hold_the_queue_and_is_told_when_it_lapses() {
    let (app, _fake) = App::with_fresh_metrics().await;
    app.auto(true).await;
    let heavy = json!({ "light": false, "kinds": ["image"], "minutes": 30 });
    assert_eq!(
        app.ask("ask-0001", "member-a", heavy.clone()).await["outcome"],
        "keeper"
    );
    // 受け持ちの判じを待つ頼みは、列を止めない: 後ろの範囲の内の頼みは、列の頭として割り当たる。
    let light = app.ask("ask-0002", "member-b", json!({})).await;
    assert_eq!(light["outcome"], "placed", "{light}");
    assert_eq!(light["ahead"], 0);
    // 受け取りの印。
    assert_eq!(
        app.ask("ask-0002", "member-b", json!({})).await["outcome"],
        "placed"
    );
    // 30 分までは列に残る。
    app.age_asks(29 * 60).await;
    assert_eq!(app.waiting_ids().await, ["ask-0001"]);
    assert_eq!(
        app.ask("ask-0003", "member-c", heavy.clone()).await["outcome"],
        "keeper"
    );
    assert_eq!(app.get("/notices").await["notices"], json!([]));
    // 30 分を過ぎたら、列から外して、知らせを控える（黙って消さない）。
    app.age_asks(2 * 60).await;
    let back = app.ask("ask-0001", "member-a", heavy).await;
    assert_eq!(back["outcome"], "closed");
    assert_eq!(back["ask"]["state"], "expired");
    assert_eq!(app.waiting_ids().await, ["ask-0003"]);
    let notices = app.get("/notices").await["notices"].clone();
    assert_eq!(notices.as_array().map(Vec::len), Some(1), "{notices}");
    assert_eq!(notices[0]["kind"], "askExpired");
    assert_eq!(notices[0]["key"], "member-a");
    assert_eq!(notices[0]["ask"]["id"], "ask-0001");
    assert_eq!(notices[0]["ask"]["state"], "expired");
    // 受け取れば、一覧から消える。
    let (status, _, taken) = app
        .json(
            Method::POST,
            &format!("/notices/{}/take", notices[0]["id"]),
            json!({ "by": "devops-a" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(taken["taken"], true);
    assert_eq!(app.get("/notices").await["notices"], json!([]));

    // 受け持ちが 30 分を過ぎてから名指して置いても、その頼みは「置いた」になる（外して「頼み直す」と知らせない）。
    app.age_asks(29 * 60).await;
    let later = unix_now() as i64 + 21 * 60;
    let (status, _, placed) = app
        .place(
            "member-c",
            json!({
                "kinds": ["image"], "askId": "ask-0003", "what": "image の build",
                "start": rfc3339(later)
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{placed}");
    assert_eq!(placed["outcome"], "placed", "{placed}");
    assert_eq!(app.waiting_ids().await, Vec::<String>::new());
    let seen = app
        .ask(
            "ask-0003",
            "member-c",
            json!({ "light": false, "kinds": ["image"], "minutes": 30 }),
        )
        .await;
    assert_eq!(seen["outcome"], "placed", "{seen}");
    assert_eq!(seen["permit"]["id"], placed["permit"]["id"]);
    assert_eq!(app.get("/notices").await["notices"], json!([]));
    // 列から外した後の頼みには、置かない。
    let (status, _, _) = app
        .place(
            "member-a",
            json!({
                "kinds": ["image"], "askId": "ask-0001", "what": "image の build",
                "start": rfc3339(later + 31 * 60)
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
}

#[tokio::test]
async fn nothing_is_placed_while_metrics_are_stale_or_load_is_high() {
    // 計測に繋がらない。
    let app = App::new().await;
    app.auto(true).await;
    let asked = app.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(asked["outcome"], "waiting");
    assert_eq!(asked["ask"]["hold"], "metrics");
    // 計測の一部が古い（memory pressure が 200 秒前）。
    let at = unix_now();
    let fake = FakeMetrics::start(move |ask| full(ask, at, at - 200.0)).await;
    let stale = App::with_metrics(Metrics::new(&fake.api)).await;
    stale.auto(true).await;
    assert_eq!(
        stale.ask("ask-0001", "member-a", json!({})).await["ask"]["hold"],
        "metrics"
    );
    // load が範囲の線（20）以上。
    let busy = FakeMetrics::start(move |ask| match ask {
        asks::LOAD1 => vector(&[(&[], 20.0)]),
        other => full(other, at, at),
    })
    .await;
    let loaded = App::with_metrics(Metrics::new(&busy.api)).await;
    loaded.auto(true).await;
    let held = loaded.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(held["outcome"], "waiting");
    assert_eq!(held["ask"]["hold"], "load");
    assert_eq!(held["ask"]["load1"], 20.0);
    assert_eq!(loaded.get("/permits").await["permits"], json!([]));
}

#[tokio::test]
async fn an_auto_permit_is_cancelled_when_the_asker_never_comes_back() {
    let (app, _fake) = App::with_fresh_metrics().await;
    app.auto(true).await;
    // 受け取りの印（聞き直し）も回の始まりも無いまま 30 秒たつと、次の書く操作が取り消す。
    assert_eq!(
        app.ask("ask-0001", "member-a", json!({})).await["outcome"],
        "placed"
    );
    app.age_asks(31).await;
    let next = app.ask("ask-0002", "member-b", json!({})).await;
    assert_eq!(next["outcome"], "placed");
    let keys: Vec<Value> = app.get("/permits").await["permits"]
        .as_array()
        .expect("割り当ての並び")
        .iter()
        .map(|permit| permit["key"].clone())
        .collect();
    assert_eq!(keys, [json!("member-b")]);
    let lost = app.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(lost["outcome"], "closed");
    assert_eq!(lost["ask"]["state"], "expired");
    // 聞き直した（受け取りの印の在る）頼みの割り当ては、残る。
    assert_eq!(
        app.ask("ask-0002", "member-b", json!({})).await["outcome"],
        "placed"
    );
    app.age_asks(31).await;
    app.age(1).await;
    assert_eq!(
        app.ask("ask-0003", "member-c", json!({})).await["outcome"],
        "placed"
    );
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    // 印が無くても、回を始めた割り当ては残る。
    let begun = app.begin("run-0001", "member-c", json!({})).await;
    assert_eq!(begun["outcome"], "go", "{begun}");
    app.age_asks(31).await;
    app.ask("ask-0004", "member-d", json!({})).await;
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
}

#[tokio::test]
async fn the_scope_is_put_by_the_keeper_and_checked() {
    let (app, _fake) = App::with_fresh_metrics().await;
    app.auto(true).await;
    let mut scope = app.get("/scope").await["scope"].clone();
    // 種は、軽い割り当ての種だけ。数は 1 以上。
    for (name, value) in [
        ("kinds", json!(["cargo", "image"])),
        ("kinds", json!([])),
        ("pollSeconds", json!(0)),
    ] {
        let mut bad = scope.clone();
        bad[name] = value;
        let (status, _, _) = app
            .json(
                Method::PUT,
                "/scope",
                json!({ "scope": bad, "by": "devops-a" }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
    }
    // 範囲を狭めると、前は内だった頼みが外になる。
    scope["maxMinutes"] = json!(10);
    scope["kinds"] = json!(["vitest"]);
    let (status, _, put) = app
        .json(
            Method::PUT,
            "/scope",
            json!({ "scope": scope, "by": "devops-a" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{put}");
    assert_eq!(app.get("/scope").await["scope"]["maxMinutes"], 10);
    let asked = app.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(asked["outcome"], "keeper");
    assert_eq!(asked["ask"]["outside"], json!(["kind", "minutes"]));
    // 自動を止めると、範囲の内の頼みも受け持ちへ回る。
    app.auto(false).await;
    let inside = app
        .ask(
            "ask-0002",
            "member-b",
            json!({ "kinds": ["vitest"], "minutes": 10 }),
        )
        .await;
    assert_eq!(inside["ask"]["hold"], "autoOff");
}

#[tokio::test]
async fn asks_held_only_by_auto_off_leave_the_queue_when_auto_comes_back() {
    let (app, _fake) = App::with_fresh_metrics().await;
    // 自動を止めている間の頼み（範囲の内）と、範囲の外の頼み。
    assert_eq!(
        app.ask("ask-0001", "member-a", json!({})).await["ask"]["hold"],
        "autoOff"
    );
    let heavy = json!({ "light": false, "kinds": ["image"], "minutes": 30 });
    // 自動が止まっていても、範囲の外の訳が先に付く。
    assert_eq!(
        app.ask("ask-0002", "member-b", heavy).await["ask"]["hold"],
        "outside"
    );
    app.auto(true).await;
    // 戻すと、止めていた事だけが訳の頼みは外れる。範囲の外の頼みは残る。
    assert_eq!(app.waiting_ids().await, ["ask-0002"]);
    assert_eq!(
        app.ask("ask-0001", "member-a", json!({})).await["outcome"],
        "closed"
    );
    let (_, _, gone) = app
        .json(
            Method::POST,
            "/asks/ask-0002/withdraw",
            json!({ "by": "member" }),
        )
        .await;
    assert_eq!(gone["withdrawn"], true);
    // 範囲の上限を線の値（maxRuns 99）より大きく置いても、置く回数は線の値まで。
    let mut wide = app.get("/scope").await["scope"].clone();
    wide["maxRuns"] = json!(500);
    wide["maxPer30"] = json!(500);
    let (status, _, _) = app
        .json(
            Method::PUT,
            "/scope",
            json!({ "scope": wide, "by": "devops-a" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // 新しい頼みは、列の頭で通る。
    let placed = app.ask("ask-0003", "member-c", json!({})).await;
    assert_eq!(placed["outcome"], "placed", "{placed}");
    assert_eq!(placed["permit"]["runs"], 99);
    assert_eq!(placed["permit"]["per30"], 99);
}

#[tokio::test]
async fn an_ask_is_checked_like_a_permit_before_it_joins_the_queue() {
    let (app, _fake) = App::with_fresh_metrics().await;
    // 割り当てを置く時に断る形は、列に入れる前に断る（待たせてから断らない）。
    for extra in [
        json!({ "key": "member a" }),
        json!({ "key": "member|a" }),
        json!({ "what": "cargo test | tail" }),
        json!({ "kinds": [] }),
        json!({ "kinds": ["image"] }),
        json!({ "runs": 3, "per30": 4 }),
        json!({ "minutes": 61 }),
    ] {
        let mut body = json!({
            "id": "ask-0001", "key": "member-a", "project": "project-a", "what": "cargo test",
            "minutes": 20, "light": true, "kinds": ["cargo"], "lines": lines(), "by": "member"
        });
        for (name, value) in extra.as_object().expect("欄の表") {
            body[name] = value.clone();
        }
        let (status, _, answer) = app.json(Method::POST, "/asks", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra} {answer}");
    }
    assert_eq!(app.waiting_ids().await, Vec::<String>::new());
}

// ---- 手の道の間 ----

#[tokio::test]
async fn nothing_is_written_while_manual() {
    let (app, _fake) = App::with_fresh_metrics().await;
    app.auto(true).await;
    app.place("member-a", json!({})).await;
    app.begin("run-0001", "member-a", json!({})).await;
    assert_eq!(app.get("/manual").await["manual"], false);
    let manual = |on: bool| {
        app.json(
            Method::PUT,
            "/manual",
            json!({ "on": on, "by": "devops-a" }),
        )
    };
    let (status, _, turned) = manual(true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(turned, json!({ "manual": true, "was": false }));
    // 書く操作は、全て 409 で断る（割り当ても回も頼みも、置かない・消さない・替えない）。
    let from = rfc3339(unix_now() as i64);
    let writes = [
        (
            Method::PUT,
            "/lines",
            json!({ "lines": lines(), "by": "devops-a" }),
        ),
        (
            Method::POST,
            "/permits",
            json!({
                "key": "member-b", "project": "project-a", "what": "cargo test", "minutes": 30,
                "lines": lines(), "by": "devops-a"
            }),
        ),
        (
            Method::POST,
            "/permits/remove",
            json!({ "key": "member-a", "from": from, "how": "end", "by": "devops-a" }),
        ),
        (
            Method::POST,
            "/runs",
            json!({
                "id": "run-0002", "key": "member-a", "project": "project-a", "kind": "cargo",
                "command": "cargo test", "worktree": "/work/tree-a", "dir": ".",
                "shape": "cargo test", "print": "print-1", "load1": 3.0, "lines": lines(),
                "by": "member"
            }),
        ),
        (Method::POST, "/runs/run-0001/beat", json!({})),
        (
            Method::POST,
            "/runs/run-0001/end",
            json!({ "seconds": 3.0, "by": "member" }),
        ),
        (
            Method::POST,
            "/runs/gone",
            json!({ "gone": [{ "id": "run-0001", "pid": 4242 }], "by": "patrol" }),
        ),
        (Method::POST, "/notices/1/take", json!({ "by": "devops-a" })),
        (
            Method::POST,
            "/asks",
            json!({
                "id": "ask-0001", "key": "member-b", "project": "project-a", "what": "cargo test",
                "minutes": 20, "light": true, "kinds": ["cargo"], "lines": lines(), "by": "member"
            }),
        ),
        (
            Method::POST,
            "/asks/ask-0001/withdraw",
            json!({ "by": "member" }),
        ),
        (
            Method::PUT,
            "/scope",
            json!({ "scope": app.get("/scope").await["scope"], "by": "devops-a" }),
        ),
        (
            Method::PUT,
            "/auto",
            json!({ "on": false, "by": "devops-a" }),
        ),
    ];
    for (method, uri, body) in writes {
        let (status, kind, _) = app.json(method, uri, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}");
        assert_eq!(kind.as_deref(), Some("ManualMode"), "{uri}");
    }
    // 読む操作は応える。前の記録は、そのまま。
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(app.running_ids().await, ["run-0001"]);
    assert_eq!(app.waiting_ids().await, Vec::<String>::new());
    assert_eq!(app.get("/scope").await["auto"], true);
    // 外すと、また書ける。
    let (_, _, turned) = manual(false).await;
    assert_eq!(turned, json!({ "manual": false, "was": true }));
    let ended = app.end("run-0001", 3.0).await;
    assert_eq!(ended["ended"], true);
}

#[tokio::test]
async fn manual_can_be_turned_without_a_server() {
    let app = App::new().await;
    // 副命令の中身: 網を通さず、同じ Router へ 1 つ送る。
    let (status, body) = resource_scheduler::offline::call(
        app.db.clone(),
        Method::PUT,
        "/manual",
        Some(json!({ "on": true, "by": "devops-a" }).to_string()),
    )
    .await
    .expect("打てる");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("JSON"),
        json!({ "manual": true, "was": false })
    );
    // 状態は DB に在るので、server の側からも見える。
    assert_eq!(app.get("/manual").await["manual"], true);
    let (status, body) =
        resource_scheduler::offline::call(app.db.clone(), Method::GET, "/manual", None)
            .await
            .expect("打てる");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("JSON"),
        json!({ "manual": true })
    );
}

#[tokio::test]
async fn the_offline_door_does_not_make_a_missing_db() {
    let dir = TempDir::new();
    let path = dir.0.join("missing.db");
    // 無い DB は、作らずに断る（volume の付け忘れで、空の DB を「手の道の間」にしない）。
    match Db::open_existing(&path).await {
        Err(e) => assert!(e.to_string().contains("DB の file が無い"), "{e}"),
        Ok(_) => panic!("無い DB を開けた"),
    }
    assert!(!path.exists());
    // 在る DB は開く。
    Db::open(&path).await.expect("作る").close().await;
    let db = Db::open_existing(&path).await.expect("在る DB を開く");
    db.close().await;
}

// ---- 記録をまとめて出す・判じないで入れる ----

/// 入れる割り当ての記録。
fn permit_record(key: &str, from: i64, minutes: i64) -> Value {
    json!({
        "key": key, "project": "project-a", "what": "image の build",
        "from": rfc3339(from), "until": rfc3339(from + minutes * 60), "kinds": ["image"]
    })
}

/// 入れる回の記録（割り当ての内の回）。
fn run_record(id: &str, key: &str, at: i64, permit_from: i64) -> Value {
    json!({
        "id": id, "key": key, "project": "project-a", "kind": "image", "mode": "permit",
        "at": rfc3339(at), "permitFrom": rfc3339(permit_from), "worktree": "/work/tree-a",
        "dir": ".", "shape": "container build", "command": "container build -t x .",
        "pid": 4242
    })
}

impl App {
    async fn import(&self, body: Value) -> Value {
        let (status, _, answer) = self.json(Method::POST, "/records", body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer
    }

    async fn manual(&self, on: bool) {
        let (status, _, _) = self
            .json(
                Method::PUT,
                "/manual",
                json!({ "on": on, "by": "devops-a" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
}

#[tokio::test]
async fn raw_runs_go_in_while_the_service_judges() {
    let app = App::new().await;
    let now = unix_now() as i64;
    // 素で打つ印の割り当てで守りが通した回（host が数えて通した回）も、いつでも受ける。割り当ての回数に数わる。
    let (_, _, raw_permit) = app
        .place(
            "member-d",
            json!({ "raw": true, "kinds": ["cargo"], "runs": 1 }),
        )
        .await;
    assert_eq!(raw_permit["outcome"], "placed", "{raw_permit}");
    let raw = app
        .import(json!({
            "runs": [{
                "id": "raw-00001", "key": "member-d", "project": "project-a", "kind": "cargo",
                "mode": "raw", "at": rfc3339(now), "permitFrom": raw_permit["permit"]["from"],
                "worktree": "/work/tree-d", "dir": ".", "shape": "cargo test",
                "command": "cargo test"
            }],
            "by": "member"
        }))
        .await;
    assert_eq!(
        (&raw["manual"], &raw["runsAdded"]),
        (&json!(false), &json!(1))
    );
    let spent = app.begin("run-0009", "member-d", json!({})).await;
    assert_eq!(spent["refusal"]["reason"], "runsSpent", "{spent}");
    // 素の回は、流れている回に数えない。
    assert_eq!(app.running_ids().await, Vec::<String>::new());
    // 素でも push でもない回が 1 つでも混じれば、サービスの道の間は受けない。
    let (status, kind, _) = app
        .json(
            Method::POST,
            "/records",
            json!({
                "runs": [
                    { "id": "raw-00002", "key": "member-d", "project": "project-a", "kind": "cargo",
                      "mode": "raw", "at": rfc3339(now),
                      "permitFrom": raw_permit["permit"]["from"], "worktree": "/work/tree-d", "dir": ".",
                      "shape": "cargo test", "command": "cargo test" },
                    { "id": "short-001", "key": "member-d", "project": "project-a", "kind": "cargo",
                      "mode": "short", "at": rfc3339(now), "worktree": "/work/tree-d", "dir": ".",
                      "shape": "cargo test", "command": "cargo test" }
                ],
                "by": "member"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(kind.as_deref(), Some("NotManualMode"));
}

#[tokio::test]
async fn records_go_in_without_judging_only_while_manual() {
    let app = App::new().await;
    let now = unix_now() as i64;
    // 時刻の重なる重い割り当て 2 つと、その 1 つの内の回（判じる操作なら、2 つ目は置けない）。
    let both = json!({
        "permits": [permit_record("member-a", now - 60, 30), permit_record("member-b", now - 30, 30)],
        "runs": [run_record("run-0001", "member-a", now - 20, now - 60)],
        "by": "devops-a"
    });
    // サービスの道の間は、受けない。
    let (status, kind, _) = app.json(Method::POST, "/records", both.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(kind.as_deref(), Some("NotManualMode"));
    assert_eq!(app.get("/records").await["permits"], json!([]));
    // 割り当てを取らない push の確かめの回だけなら、いつでも受ける。
    let pushed = app
        .import(json!({
            "runs": [{
                "id": "push-0001", "key": "member-c", "project": "project-a", "kind": "cargo",
                "mode": "push", "at": rfc3339(now - 90), "worktree": "/work/tree-c", "dir": ".",
                "shape": "cargo test", "command": "cargo test", "ended": rfc3339(now - 60),
                "seconds": 30.0, "status": 0
            }],
            "by": "member"
        }))
        .await;
    assert_eq!(pushed["manual"], false);
    assert_eq!(pushed["runsAdded"], 1);

    // 「手の道の間」は、判じないで入る。
    app.manual(true).await;
    let put = app.import(both.clone()).await;
    assert_eq!(put["manual"], true);
    assert_eq!(
        (&put["permitsAdded"], &put["runsAdded"]),
        (&json!(2), &json!(1))
    );
    let out = app.get("/records").await;
    assert_eq!(out["manual"], true);
    let keys: Vec<&str> = out["permits"]
        .as_array()
        .expect("並び")
        .iter()
        .filter_map(|permit| permit["key"].as_str())
        .collect();
    assert_eq!(keys, ["member-a", "member-b"]);
    assert_eq!(out["runs"].as_array().map(Vec::len), Some(1));
    // 回は、Key と始まりの合う割り当てに結ばれる。
    assert_eq!(out["runs"][0]["permit"], out["permits"][0]["id"]);
    assert_eq!(out["runs"][0]["permitFrom"], out["permits"][0]["from"]);
    // 同じ記録をもう 1 度入れても、行は増えない。
    let again = app.import(both).await;
    assert_eq!(
        (&again["permitsAdded"], &again["permitsKnown"]),
        (&json!(0), &json!(2))
    );
    assert_eq!(
        (&again["runsAdded"], &again["runsKnown"]),
        (&json!(0), &json!(1))
    );
    assert_eq!(
        app.get("/records").await["permits"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );

    // 回の終わりを足す。終わった回は、遅れて届いた古い記録（終わりの無い物）で戻らない。
    let mut ended = run_record("run-0001", "member-a", now - 20, now - 60);
    ended["ended"] = json!(rfc3339(now - 5));
    ended["seconds"] = json!(15.0);
    ended["status"] = json!(0);
    app.import(json!({ "runs": [ended], "by": "devops-a" }))
        .await;
    assert_eq!(app.get("/records").await["runs"], json!([]));
    app.import(json!({
        "runs": [run_record("run-0001", "member-a", now - 20, now - 60)], "by": "devops-a"
    }))
    .await;
    assert_eq!(app.get("/records").await["runs"], json!([]));

    // 消した割り当ての記録。始まってから終えた割り当ては、消す前の古い記録が遅れて届いても、生き返らない。
    let mut removed = permit_record("member-a", now - 60, 30);
    removed["removed"] = json!(rfc3339(now - 2));
    removed["removedHow"] = json!("end");
    let gone = app
        .import(json!({ "permits": [removed], "by": "devops-a" }))
        .await;
    assert_eq!(
        (&gone["permitsAdded"], &gone["permitsKnown"]),
        (&json!(0), &json!(1))
    );
    assert_eq!(
        app.get("/records").await["permits"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let stale = app
        .import(json!({ "permits": [permit_record("member-a", now - 60, 30)], "by": "devops-a" }))
        .await;
    assert_eq!(
        (&stale["permitsAdded"], &stale["permitsKnown"]),
        (&json!(0), &json!(1))
    );
    assert_eq!(
        app.get("/records").await["permits"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    // replacePermits: 並べなかった割り当てを、消した事にする。
    let later = app
        .import(json!({ "permits": [permit_record("member-c", now + 600, 30)], "by": "devops-a" }))
        .await;
    assert_eq!(later["permitsAdded"], 1);
    let only = app
        .import(json!({
            "permits": [permit_record("member-b", now - 30, 30)], "replacePermits": true,
            "by": "devops-a"
        }))
        .await;
    assert_eq!(
        (&only["permitsKnown"], &only["permitsRemoved"]),
        (&json!(1), &json!(1))
    );
    let left = app.get("/records").await["permits"].clone();
    assert_eq!(left.as_array().map(Vec::len), Some(1), "{left}");
    assert_eq!(left[0]["key"], "member-b");
}

/// DB の割り当ての行の数（消した行も）。
async fn permit_rows(app: &App) -> i64 {
    sqlx::query_scalar("select count(*) from permits")
        .fetch_one(app.db.read())
        .await
        .expect("数えられる")
}

#[tokio::test]
async fn a_cancelled_and_replaced_permit_does_not_grow_when_sent_twice() {
    let app = App::new().await;
    app.manual(true).await;
    let now = unix_now() as i64;
    // 始まる前に取り消した割り当てと、同じ Key・同じ始まりで置き直した割り当て（file に書かれた順）。
    let mut cancelled = permit_record("member-a", now + 600, 30);
    cancelled["removed"] = json!(rfc3339(now - 30));
    cancelled["removedHow"] = json!("cancel");
    let file = json!({
        "permits": [cancelled, permit_record("member-a", now + 600, 30)], "by": "devops-a"
    });
    let first = app.import(file.clone()).await;
    assert_eq!(first["permitsAdded"], 2);
    assert_eq!(permit_rows(&app).await, 2);
    // もう 1 度入れても、行は増えず、置き直した割り当ては生きたまま。
    let again = app.import(file).await;
    assert_eq!(
        (&again["permitsAdded"], &again["permitsKnown"]),
        (&json!(0), &json!(2))
    );
    assert_eq!(permit_rows(&app).await, 2);
    let out = app.get("/records").await["permits"].clone();
    assert_eq!(out.as_array().map(Vec::len), Some(1), "{out}");
}

#[tokio::test]
async fn a_push_record_cannot_touch_a_run_inside_a_permit() {
    let app = App::new().await;
    let now = unix_now() as i64;
    // 「手の道の間」に、割り当てと、その内の流れている回を入れる。
    app.manual(true).await;
    app.import(json!({
        "permits": [permit_record("member-a", now - 60, 30)],
        "runs": [run_record("run-0001", "member-a", now - 20, now - 60)],
        "by": "devops-a"
    }))
    .await;
    app.manual(false).await;
    // サービスの道の間に、push の回の記録で、同じ id の回を終わった事にはできない。
    let (status, kind, answer) = app
        .json(
            Method::POST,
            "/records",
            json!({
                "runs": [{
                    "id": "run-0001", "key": "member-a", "project": "project-a", "kind": "image",
                    "mode": "push", "at": rfc3339(now - 20), "worktree": "/work/tree-a",
                    "dir": ".", "shape": "container build", "command": "container build -t x .",
                    "ended": rfc3339(now - 5), "seconds": 15.0, "status": 0
                }],
                "by": "member"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(kind.as_deref(), Some("ValidationException"));
    let out = app.get("/records").await;
    assert_eq!(out["runs"].as_array().map(Vec::len), Some(1), "{out}");
    assert_eq!(out["runs"][0]["id"], "run-0001");
}

#[tokio::test]
async fn replace_permits_drops_a_held_over_permit_that_is_not_listed() {
    let app = App::new().await;
    // 判じる操作を 1 度呼んで、線の値の組を覚えさせる（空けない時刻は、回の長さの上限から出す）。
    let (status, _, _) = app.place("member-z", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    app.manual(true).await;
    let now = unix_now() as i64;
    // いつまでは過ぎたが、流れている回が在るので空けていない割り当て。
    app.import(json!({
        "permits": [permit_record("member-a", now - 600, 5)],
        "runs": [run_record("run-0001", "member-a", now - 500, now - 600)],
        "by": "devops-a"
    }))
    .await;
    let held = app.get("/records").await["permits"].clone();
    assert_eq!(held.as_array().map(Vec::len), Some(2), "{held}");
    assert!(
        held.as_array()
            .expect("並び")
            .iter()
            .any(|permit| permit["key"] == "member-a" && permit.get("heldUntil").is_some()),
        "{held}"
    );
    // 並べずに戻すと、消した事になる（回が DB で開いたままでも）。
    let back = app
        .import(json!({ "permits": [], "replacePermits": true, "by": "devops-a" }))
        .await;
    assert_eq!(back["permitsRemoved"], 2);
    assert_eq!(app.get("/records").await["permits"], json!([]));
}

#[tokio::test]
async fn bad_records_put_nothing_in() {
    let app = App::new().await;
    app.manual(true).await;
    let now = unix_now() as i64;
    let good = permit_record("member-a", now - 60, 30);
    let mut no_from = run_record("run-0001", "member-a", now - 20, now - 60);
    no_from
        .as_object_mut()
        .expect("欄の表")
        .remove("permitFrom");
    let mut half = permit_record("member-b", now, 30);
    half["removed"] = json!(rfc3339(now));
    let mut backwards = permit_record("member-b", now, 30);
    backwards["until"] = json!(rfc3339(now - 1));
    for (permits, runs) in [
        // 割り当ての内の回なのに、割り当ての始まりが無い。
        (json!([good]), json!([no_from])),
        // Key と始まりの合う割り当てが無い。
        (
            json!([good]),
            json!([run_record("run-0001", "member-a", now - 20, now - 61)]),
        ),
        (
            json!([good]),
            json!([run_record("run-0001", "member-z", now - 20, now - 60)]),
        ),
        // 消した時刻だけで、消し方が無い。
        (json!([good, half]), json!([])),
        // いつまでが始まりより前。
        (json!([good, backwards]), json!([])),
        // 回の id の形。
        (
            json!([good]),
            json!([run_record("run 1", "member-a", now - 20, now - 60)]),
        ),
    ] {
        let body = json!({ "permits": permits, "runs": runs, "by": "devops-a" });
        let (status, _, answer) = app.json(Method::POST, "/records", body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} {answer}");
        // 1 つでも入れられなければ、何も入れない。
        assert_eq!(app.get("/records").await["permits"], json!([]), "{body}");
    }
}

#[tokio::test]
async fn going_manual_and_back_carries_what_happened_meanwhile() {
    let app = App::new().await;
    // サービスの道: 判じて、割り当てを置き、回を始める。
    let (_, _, placed) = app.place("member-a", json!({})).await;
    assert_eq!(placed["outcome"], "placed");
    app.begin("run-0001", "member-a", json!({})).await;

    // 手の道へ: 「手の道の間」にしてから、今の割り当てと流れている回を出す（host の file に置く元）。
    app.manual(true).await;
    let (status, kind, _) = app
        .json(
            Method::POST,
            "/runs/run-0001/end",
            json!({ "seconds": 3.0, "status": 0, "by": "member" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(kind.as_deref(), Some("ManualMode"));
    let out = app.get("/records").await;
    assert_eq!(out["permits"].as_array().map(Vec::len), Some(1));
    assert_eq!(out["runs"].as_array().map(Vec::len), Some(1));
    let run = &out["runs"][0];
    assert_eq!(run["id"], "run-0001");
    assert_eq!(run["permitFrom"], out["permits"][0]["from"]);

    // 手の道の間に、file の側で: run-0001 が終わり、member-a の割り当ても終えた。
    // member-b に割り当てが置かれ、その内で回が始まった。
    let now = unix_now() as i64;
    let mut ended = json!({
        "id": run["id"], "key": run["key"], "project": run["project"], "kind": run["kind"],
        "mode": run["mode"], "at": run["at"], "permitFrom": run["permitFrom"],
        "worktree": run["worktree"], "dir": run["dir"], "shape": run["shape"],
        "print": run["print"], "command": run["command"]
    });
    ended["ended"] = json!(rfc3339(now));
    ended["seconds"] = json!(3.0);
    ended["status"] = json!(0);
    // 戻す: 手の道の間の記録を入れてから、「手の道の間」を外す。
    let put = app
        .import(json!({
            "permits": [permit_record("member-b", now, 30)],
            "replacePermits": true,
            "runs": [ended, run_record("run-0002", "member-b", now, now)],
            "by": "devops-a"
        }))
        .await;
    assert_eq!(
        (&put["permitsAdded"], &put["permitsRemoved"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(
        (&put["runsAdded"], &put["runsKnown"]),
        (&json!(1), &json!(1))
    );
    app.manual(false).await;

    // DB では、前の回は終わっていて（流れたままに残らない）、割り当ては member-b だけ。
    assert_eq!(app.running_ids().await, ["run-0002"]);
    let permits = app.get("/permits").await["permits"].clone();
    assert_eq!(permits.as_array().map(Vec::len), Some(1), "{permits}");
    assert_eq!(permits[0]["key"], "member-b");
    // サービスの道に戻ったので、また判じて書ける。
    let done = app.end("run-0002", 5.0).await;
    assert_eq!(done["ended"], true);
}

// ---- 見回り ----

fn now_ms() -> i64 {
    (unix_now() * 1000.0) as i64
}

#[tokio::test]
async fn the_patrol_marks_a_run_whose_beats_stopped() {
    let app = App::new().await;
    let (_, _, placed) = app.place("member-a", json!({})).await;
    assert_eq!(placed["outcome"], "placed");
    app.begin("run-0001", "member-a", json!({})).await;
    let now = now_ms();
    // 起きた後の 30 秒を除いて、180 秒に届かない間は、印を付けない。
    let swept = patrol::once(&app.db, &app.patrol, now + 200_000)
        .await
        .expect("見回り");
    assert_eq!(swept.unknown, 0);
    assert!(app.get("/runs").await["runs"][0]["unknown"].is_null());
    assert_eq!(app.get("/notices").await["notices"], json!([]));
    // 届けば、印を付けて知らせを控える。回は流れているままで、割り当ても空けない。
    let swept = patrol::once(&app.db, &app.patrol, now + 215_000)
        .await
        .expect("見回り");
    assert_eq!(swept.unknown, 1);
    let run = app.get("/runs").await["runs"][0].clone();
    assert_eq!(run["id"], "run-0001");
    assert!(run["unknown"].as_str().is_some(), "{run}");
    let notices = app.get("/notices").await["notices"].clone();
    assert_eq!(notices.as_array().map(Vec::len), Some(1), "{notices}");
    assert_eq!(notices[0]["kind"], "runUnknown");
    assert_eq!(notices[0]["key"], "member-a");
    assert_eq!(notices[0]["run"]["id"], "run-0001");
    assert_eq!(notices[0]["permit"]["id"], placed["permit"]["id"]);
    assert_eq!(
        app.get("/permits").await["permits"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    // 次の見回りで、同じ回をもう 1 度は数えない。
    let swept = patrol::once(&app.db, &app.patrol, now + 230_000)
        .await
        .expect("見回り");
    assert_eq!(swept.unknown, 0);
    assert_eq!(
        app.get("/notices").await["notices"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    // 心拍が届けば、印は消える（知らせは、受け取るまで残る）。
    let (status, _, beat) = app.beat("run-0001", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{beat}");
    assert!(app.get("/runs").await["runs"][0]["unknown"].is_null());
    // 終わった回には、印を付けない。
    app.end("run-0001", 3.0).await;
    let swept = patrol::once(&app.db, &app.patrol, now + 900_000)
        .await
        .expect("見回り");
    assert_eq!(swept.unknown, 0);
}

#[tokio::test]
async fn the_patrol_clears_the_queue_without_a_caller() {
    let (app, _fake) = App::with_fresh_metrics().await;
    // 自動を止めている間の頼みは、受け持ちの判じを待つ。誰も書く操作を呼ばなくても、見回りが長さで外して知らせる。
    let asked = app.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(asked["outcome"], "keeper");
    let now = now_ms();
    let swept = patrol::once(&app.db, &app.patrol, now + 29 * 60_000)
        .await
        .expect("見回り");
    assert!(!swept.manual);
    assert_eq!(app.waiting_ids().await, ["ask-0001"]);
    patrol::once(&app.db, &app.patrol, now + 31 * 60_000)
        .await
        .expect("見回り");
    assert_eq!(app.waiting_ids().await, Vec::<String>::new());
    let notices = app.get("/notices").await["notices"].clone();
    assert_eq!(notices[0]["kind"], "askExpired");
    assert_eq!(notices[0]["ask"]["id"], "ask-0001");
}

#[tokio::test]
async fn the_patrol_writes_nothing_while_manual() {
    let app = App::new().await;
    let (_, _, placed) = app.place("member-a", json!({})).await;
    assert_eq!(placed["outcome"], "placed");
    app.begin("run-0001", "member-a", json!({})).await;
    app.manual(true).await;
    let swept = patrol::once(&app.db, &app.patrol, now_ms() + 900_000)
        .await
        .expect("見回り");
    assert!(swept.manual);
    assert_eq!(swept.unknown, 0);
    assert!(app.get("/runs").await["runs"][0]["unknown"].is_null());
    assert_eq!(app.get("/notices").await["notices"], json!([]));
}

#[tokio::test]
async fn the_patrol_does_not_count_beats_missed_while_manual() {
    // 1 時間前に起きた server。10 分前に始まった回の心拍は、「手の道の間」の間、届いていない。
    let now = now_ms();
    let app = App::with_patrol(
        Metrics::new("http://127.0.0.1:1"),
        Patrol::new(now - 3_600_000),
    )
    .await;
    let (_, _, placed) = app.place("member-a", json!({})).await;
    assert_eq!(placed["outcome"], "placed");
    app.begin("run-0001", "member-a", json!({})).await;
    sqlx::query("update runs set at_ms = at_ms - 600000")
        .execute(app.db.write())
        .await
        .expect("回をずらす");
    app.manual(true).await;
    app.manual(false).await;
    // 外した後の 30 秒を除いて、180 秒に届かない間は、印を付けない。
    let swept = patrol::once(&app.db, &app.patrol, now + 200_000)
        .await
        .expect("見回り");
    assert_eq!(swept.unknown, 0);
    assert_eq!(app.get("/notices").await["notices"], json!([]));
    // 届けば、付ける。
    let swept = patrol::once(&app.db, &app.patrol, now_ms() + 215_000)
        .await
        .expect("見回り");
    assert_eq!(swept.unknown, 1);
    // 判じないで入れた記録の心拍が、前より新しければ、印は消える。
    assert!(
        app.get("/runs").await["runs"][0]["unknown"]
            .as_str()
            .is_some()
    );
    app.manual(true).await;
    let mut beaten = run_record("run-0001", "member-a", now / 1000 - 600, now / 1000);
    beaten["beat"] = json!(rfc3339(now / 1000 + 300));
    app.import(json!({ "runs": [beaten], "by": "devops-a" }))
        .await;
    assert!(app.get("/runs").await["runs"][0]["unknown"].is_null());
}

#[tokio::test]
async fn a_stale_patrol_shows_in_healthz_and_stops_auto_permits() {
    // 61 秒前に起きて、見回りが 1 度も済んでいない。
    let at = unix_now();
    let fake = FakeMetrics::start(move |ask| full(ask, at, at)).await;
    let app = App::with_patrol(Metrics::new(&fake.api), Patrol::new(now_ms() - 61_000)).await;
    let health = app.get("/healthz").await;
    assert_eq!(health["status"], "patrolStale");
    assert!(health["patrolled"].is_null());
    // 自動を効かせていても、範囲の内の頼みを、受け持ちの判じに回す。割り当ては置かない。
    app.auto(true).await;
    let asked = app.ask("ask-0001", "member-a", json!({})).await;
    assert_eq!(asked["outcome"], "keeper", "{asked}");
    assert_eq!(asked["ask"]["hold"], "patrolStale");
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    // 手で置く割り当てと、回は、今までどおり通る。
    let (_, _, placed) = app.place("member-b", json!({})).await;
    assert_eq!(placed["outcome"], "placed");
    // 見回りが済めば、戻る。新しい頼みは、自動で割り当たる。
    patrol::once(&app.db, &app.patrol, now_ms())
        .await
        .expect("見回り");
    let health = app.get("/healthz").await;
    assert_eq!(health["status"], "ok");
    assert!(health["patrolled"].as_str().is_some());
}

/// 入れる手の道の頼み。
fn hand_ask(id: &str, key: &str, at: i64, load1: Option<f64>) -> Value {
    let mut ask = json!({
        "id": id, "key": key, "project": "project-a", "what": "cargo test を 3 回",
        "at": rfc3339(at), "minutes": 10
    });
    if let Some(load1) = load1 {
        ask["load1"] = json!(load1);
    }
    ask
}

/// 入れる手の道の答え（軽い割り当てを置いた答え）。
fn hand_answer(ask: &str, key: &str, at: i64) -> Value {
    json!({
        "at": rfc3339(at), "key": key, "project": "project-a", "how": "permit", "ask": ask,
        "what": "cargo test を 3 回", "load1": 5.0, "minutes": 10,
        "permitFrom": rfc3339(at), "permitUntil": rfc3339(at + 600),
        "light": true, "kinds": ["cargo"], "runs": 3
    })
}

#[tokio::test]
async fn hand_asks_go_in_once_in_either_mode() {
    let app = App::new().await;
    let now = unix_now() as i64;
    let body = json!({
        "asks": [hand_ask("ask-0001", "member-a", now - 120, Some(5.0))],
        "answers": [
            hand_answer("ask-0001", "member-a", now - 60),
            // 頼まれずに置いた割り当ての答え（ask が無い）と、入っていない頼みの答え。
            { "at": rfc3339(now - 50), "key": "member-b", "project": "project-a", "how": "hold",
              "what": "image の build", "retry": rfc3339(now + 600) },
            { "at": rfc3339(now - 40), "key": "member-c", "project": "project-a", "how": "busy",
              "ask": "ask-gone-1", "what": "e2e 一式", "holding": 1 }
        ],
        "by": "host-mirror"
    });
    // サービスの道の間でも受ける（割り当てと回には触れない）。
    let (status, _, first) = app.json(Method::POST, "/records/asks", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["asksAdded"], 1);
    assert_eq!(first["answersAdded"], 3);
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    assert_eq!(app.get("/asks").await["asks"], json!([]));
    // 「手の道の間」も受け、同じ記録は増えない。
    app.manual(true).await;
    let (status, _, again) = app.json(Method::POST, "/records/asks", body).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["asksAdded"], 0);
    assert_eq!(again["asksKnown"], 1);
    assert_eq!(again["answersAdded"], 0);
    assert_eq!(again["answersKnown"], 3);
}

#[tokio::test]
async fn invalid_hand_asks_put_nothing_in() {
    let app = App::new().await;
    let now = unix_now() as i64;
    let good = hand_ask("ask-0001", "member-a", now - 120, None);
    let (status, _, _) = app
        .json(
            Method::POST,
            "/records/asks",
            json!({ "asks": [good], "by": "host-mirror" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let mut placed_hold = hand_answer("ask-0002", "member-b", now - 60);
    placed_hold["how"] = json!("hold");
    let mut half = hand_answer("ask-0002", "member-b", now - 60);
    half.as_object_mut().expect("答え").remove("permitUntil");
    let mut no_minutes = hand_ask("ask-0003", "member-b", now - 90, None);
    no_minutes["minutes"] = json!(0);
    let bad = [
        // 同じ id で Key の違う頼み。
        json!({ "asks": [hand_ask("ask-0001", "member-b", now - 120, None)] }),
        json!({ "asks": [no_minutes] }),
        json!({ "asks": [hand_ask("x", "member-b", now - 120, None)] }),
        // 割り当てを置かない答えに、置いた割り当て。片方だけの時刻。
        json!({ "answers": [placed_hold] }),
        json!({ "answers": [half] }),
    ];
    for mut body in bad {
        // 一緒に送った良い頼みも、入らない。
        body["by"] = json!("host-mirror");
        if body.get("asks").is_none() {
            body["asks"] = json!([hand_ask("ask-0009", "member-z", now - 100, None)]);
        }
        let (status, kind, answer) = app.json(Method::POST, "/records/asks", body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} → {answer}");
        assert_eq!(kind.as_deref(), Some("ValidationException"));
    }
    let (status, _, replayed) = app
        .json(
            Method::POST,
            "/records/asks/replay",
            json!({ "from": rfc3339(now - 3600), "until": rfc3339(now + 60), "lines": lines() }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    let ids: Vec<&str> = replayed["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["ask"]["id"].as_str())
        .collect();
    assert_eq!(ids, ["ask-0001"]);
}

#[tokio::test]
async fn history_lists_removed_permits_and_ended_runs() {
    let app = App::new().await;
    app.manual(true).await;
    let now = unix_now() as i64;
    let mut removed = permit_record("member-a", now - 3000, 30);
    removed["removed"] = json!(rfc3339(now - 2400));
    removed["removedHow"] = json!("end");
    let mut ended = run_record("run-0001", "member-a", now - 2900, now - 3000);
    ended["ended"] = json!(rfc3339(now - 2500));
    ended["seconds"] = json!(400.0);
    ended["status"] = json!(0);
    app.import(json!({
        "permits": [removed, permit_record("member-b", now - 60, 30)],
        "runs": [ended, run_record("run-0002", "member-b", now - 30, now - 60)],
        "by": "devops-a"
    }))
    .await;
    // 今を読む口は、消した割り当てと終わった回を出さない。
    let live = app.get("/records").await;
    assert_eq!(live["permits"].as_array().map(Vec::len), Some(1));
    assert_eq!(live["runs"].as_array().map(Vec::len), Some(1));
    // 過ぎた記録を読む口は、どちらも出す。
    let all = app
        .get(&format!(
            "/records/history?from={}&until={}",
            rfc3339(now - 3600),
            rfc3339(now + 60)
        ))
        .await;
    let permits = all["permits"].as_array().expect("permits");
    assert_eq!(permits.len(), 2, "{all}");
    assert_eq!(permits[0]["key"], "member-a");
    assert_eq!(permits[0]["removedHow"], "end");
    assert_eq!(secs_of(&permits[0]["removed"]), now - 2400);
    assert!(permits[1]["removed"].is_null());
    let runs = all["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 2, "{all}");
    assert_eq!(runs[0]["id"], "run-0001");
    assert_eq!(runs[0]["endedHow"], "end");
    assert_eq!(runs[0]["seconds"], 400.0);
    assert_eq!(secs_of(&runs[0]["permitFrom"]), now - 3000);
    assert!(runs[1]["ended"].is_null());
    // 間の外の物は出さない（割り当ては重なり、回は始まりで見る）。
    let late = app
        .get(&format!(
            "/records/history?from={}&until={}",
            rfc3339(now - 600),
            rfc3339(now + 60)
        ))
        .await;
    assert_eq!(late["permits"].as_array().map(Vec::len), Some(1), "{late}");
    assert_eq!(late["runs"][0]["id"], "run-0002");
    assert_eq!(late["runs"].as_array().map(Vec::len), Some(1));
    // 24 時間を越える間・逆の間は断る。
    for (from, until) in [(now - 90_000, now), (now, now - 60)] {
        let uri = format!(
            "/records/history?from={}&until={}",
            rfc3339(from),
            rfc3339(until)
        );
        let (status, kind, _) = app
            .send(
                Method::GET,
                &uri,
                Some("127.0.0.1:8812"),
                None,
                Body::empty(),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(kind.as_deref(), Some("ValidationException"));
    }
}

#[tokio::test]
async fn replay_judges_hand_asks_with_the_auto_gate_and_writes_nothing() {
    let app = App::new().await;
    // 頼んだ時刻は少し先に置く（DB に書いた時刻が、頼んだ時刻より前の割り当てを見るため）。
    let at = unix_now() as i64 + 5;
    let mut busy_load = hand_answer("ask-0003", "member-d", at + 30);
    busy_load["load1"] = json!(30.0);
    let (status, _, put) = app
        .json(
            Method::POST,
            "/records/asks",
            json!({
                "asks": [
                    hand_ask("ask-0001", "member-a", at, Some(5.0)),
                    // 答えの無い頼み・load の高い頼み・load の無い頼み。
                    hand_ask("ask-0002", "member-c", at + 1, Some(5.0)),
                    hand_ask("ask-0003", "member-d", at + 2, Some(30.0)),
                    hand_ask("ask-0004", "member-e", at + 3, None)
                ],
                "answers": [
                    // 待たせた後に置いた（置いた答えの形を使う）。
                    { "at": rfc3339(at + 10), "key": "member-a", "project": "project-a",
                      "how": "busy", "ask": "ask-0001", "what": "cargo test を 3 回", "holding": 1 },
                    hand_answer("ask-0001", "member-a", at + 20),
                    busy_load,
                    hand_answer("ask-0004", "member-e", at + 40)
                ],
                "by": "host-mirror"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{put}");
    let window = json!({ "from": rfc3339(at - 60), "until": rfc3339(at + 60), "lines": lines() });
    let (status, _, first) = app
        .json(Method::POST, "/records/asks/replay", window.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let items = first["items"].as_array().expect("items");
    assert_eq!(items.len(), 4, "{first}");
    // 範囲の内・load が低い・重なる割り当てが無い: 自動なら、頼んだ時刻から置けた。
    assert_eq!(items[0]["ask"]["id"], "ask-0001");
    assert_eq!(items[0]["outcome"], "placed", "{first}");
    assert_eq!(secs_of(&items[0]["from"]), at);
    assert_eq!(secs_of(&items[0]["until"]), at + 600);
    assert_eq!(items[0]["answer"]["how"], "permit");
    assert_eq!(items[0]["holding"], 0);
    // 置いた答えが無い: 軽い割り当てで流せる形と確かめられないので、受け持ちの判じへ。
    assert_eq!(items[1]["outcome"], "keeper");
    assert_eq!(items[1]["hold"], "outside");
    assert_eq!(items[1]["outside"], json!(["notLight", "kind"]));
    assert!(items[1]["answer"].is_null());
    // load が範囲の線以上・load の記録が無い: 列で待たせた。
    assert_eq!(items[2]["outcome"], "waiting");
    assert_eq!(items[2]["hold"], "load");
    assert_eq!(items[3]["outcome"], "waiting");
    assert_eq!(items[3]["hold"], "metrics");
    assert_eq!(first["scope"]["loadBelow"], 20);
    // 何も書かない（割り当ても、頼みの列も、線の値の覚えも）。
    assert_eq!(app.get("/permits").await["permits"], json!([]));
    assert_eq!(app.get("/asks").await["asks"], json!([]));
    assert!(app.get("/lines").await.get("lines").is_none());

    // 頼んだ時に空けていなかった、別の Key の重い割り当てが在れば、自動でも置けない。
    app.manual(true).await;
    app.import(json!({
        "permits": [permit_record("member-b", at - 60, 30)],
        "by": "devops-a"
    }))
    .await;
    let (status, _, second) = app.json(Method::POST, "/records/asks/replay", window).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["items"][0]["outcome"], "waiting", "{second}");
    assert_eq!(second["items"][0]["hold"], "busy");
    assert_eq!(second["items"][0]["holding"], 1);
}

#[tokio::test]
async fn replay_counts_a_permit_from_the_time_the_host_placed_it() {
    let app = App::new().await;
    app.manual(true).await;
    let now = unix_now() as i64;
    // 10 分前の頼み。その前から在った別の Key の重い割り当て 2 つを、今になって入れる（写しの送りが遅れた）。
    app.import(json!({
        "permits": [permit_record("member-b", now - 900, 30), permit_record("member-c", now - 900, 30)],
        "by": "host-mirror"
    }))
    .await;
    let put = |answers: Value| {
        json!({
            "asks": [hand_ask("ask-0001", "member-a", now - 600, Some(5.0))],
            "answers": answers,
            "by": "host-mirror"
        })
    };
    let (status, _, _) = app
        .json(
            Method::POST,
            "/records/asks",
            put(json!([hand_answer("ask-0001", "member-a", now - 300)])),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let window = json!({ "from": rfc3339(now - 3600), "until": rfc3339(now), "lines": lines() });
    let (_, _, first) = app
        .json(Method::POST, "/records/asks/replay", window.clone())
        .await;
    // 答えの記録が無い割り当ては、DB に書いた時刻（今）で数えるので、10 分前の頼みには重ならない。
    assert_eq!(first["items"][0]["holding"], 0, "{first}");
    assert_eq!(first["items"][0]["outcome"], "placed");
    // 置いた答え（15 分前。Key と始まりが合う）が入ると、host で置いた時刻で数える。
    let mut placed = hand_answer("ask-9999", "member-b", now - 900);
    placed["light"] = json!(false);
    placed["kinds"] = json!(["image"]);
    placed["permitUntil"] = json!(rfc3339(now + 900));
    let (status, _, _) = app
        .json(Method::POST, "/records/asks", put(json!([placed])))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, second) = app.json(Method::POST, "/records/asks/replay", window).await;
    assert_eq!(second["items"][0]["holding"], 1, "{second}");
    assert_eq!(second["items"][0]["outcome"], "waiting");
    assert_eq!(second["items"][0]["hold"], "busy");
}

#[tokio::test]
async fn a_pair_permit_joins_a_light_one_and_holds_back_a_second_while_an_unshaped_run_flows() {
    let app = App::new().await;
    let (status, _, body) = app
        .place(
            "member-a",
            json!({ "pair": true, "kinds": ["cargo"], "minutes": 60, "load1": 3.0 }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["outcome"], "placed");
    assert_eq!(body["permit"]["pair"], true);
    // 重ならない間は、軽い形の外の回も流せる。回に形と上限の欄が残る。
    let run = app
        .begin(
            "run-pair-0001",
            "member-a",
            json!({ "command": "cargo build --release", "shape": "cargo build", "lightRead": true, "lightProblem": "軽い割り当ての cargo は debug だけです" }),
        )
        .await;
    assert_eq!(run["outcome"], "go", "{run}");
    assert_eq!(run["run"]["shaped"], false);
    assert_eq!(run["run"]["loadMax"], 3.0);
    // 軽い形の外の回が流れている間は、2 つ目を重ねて置かない（その回の上限の終わりまで）。
    let (status, _, body) = app
        .place(
            "member-b",
            // 始まりの秒が同じ物とは重ねないので、少し後から。
            json!({ "light": true, "kinds": ["cargo"], "minutes": 20, "load1": 3.0, "start": rfc3339(unix_now() as i64 + 2) }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["outcome"], "running", "{body}");
    assert!(body["free"].is_string());
    // 名指しの無い割り当ては、今までどおり重ねない。
    let (_, _, body) = app
        .place(
            "member-c",
            json!({ "kinds": ["cargo"], "minutes": 20, "load1": 3.0 }),
        )
        .await;
    assert_eq!(body["outcome"], "busy");
}

#[tokio::test]
async fn a_pair_permit_is_refused_with_light_or_without_light_kinds() {
    let app = App::new().await;
    for extra in [
        json!({ "pair": true }),
        json!({ "pair": true, "kinds": ["image"] }),
        json!({ "pair": true, "light": true, "kinds": ["cargo"] }),
        json!({ "pair": true, "raw": true, "kinds": ["cargo"] }),
    ] {
        let (status, _, body) = app.place("member-a", extra).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}
