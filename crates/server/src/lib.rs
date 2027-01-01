//! resource-scheduler の server。
//!
//! 定義（model/）から作った骨（crates/resource-scheduler-sdk/）に処理（handler）を入れ、守りの層（[`guard`]）を前に掛ける。
//! 画面は持たない。
//! 今ある操作は、動いているか（healthz）・今の状態（[`state`]。計測 [`metrics`] を読む）・線の値（[`lines`]）・
//! 割り当て（[`permits`]）・回（[`runs`]）・知らせ（[`notices`]）・頼みの列（[`queue`]）・
//! 「手の道の間」（[`mode`]）・記録をまとめて出す・判じないで入れる（[`records`]）。周期の片付けは見回り（[`patrol`]）。server を起こさずに操作を打つ口は [`offline`]。
pub mod db;
mod errors;
mod generated;
mod guard;
mod hand;
mod lines;
pub mod metrics;
mod mode;
mod notices;
pub mod offline;
pub mod patrol;
mod permits;
mod queue;
mod records;
mod runs;
mod state;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::middleware;
use resource_scheduler_sdk::error::GetHealthError;
use resource_scheduler_sdk::output::GetHealthOutput;
use resource_scheduler_sdk::{ResourceScheduler, ResourceSchedulerConfig};
use tower_http::trace::{DefaultMakeSpan, DefaultOnResponse, TraceLayer};
use tracing::Level;

use crate::db::Db;
use crate::generated::Generated;
use crate::metrics::Metrics;
use crate::patrol::Patrol;

/// 1 つの問い合わせにかけてよい長さ。過ぎれば 503 `Unavailable` で返す。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// 本文の上限（4 MiB）。超えれば 413 `PayloadTooLarge` で返す。
pub const BODY_LIMIT: usize = 4 * 1024 * 1024;

/// 動かす Router（時間切れは既定）。
pub fn app(db: Arc<Db>, metrics: Arc<Metrics>, patrol: Arc<Patrol>) -> Router {
    app_with(db, metrics, patrol, REQUEST_TIMEOUT)
}

/// 動かす Router。DB と計測の読み手は、どの handler も同じ物を使う。`patrol` は見回りの心拍（回すのは呼ぶ側。
/// [`patrol::run`]）で、healthz と頼みの門が読む。
pub fn app_with(
    db: Arc<Db>,
    metrics: Arc<Metrics>,
    patrol: Arc<Patrol>,
    timeout: Duration,
) -> Router {
    // handler に DB を渡す（どの操作も同じ形: 入力だけを受け、DB は閉じ込めた写しを使う）。
    macro_rules! with_db {
        ($handler:path) => {{
            let db = db.clone();
            move |input| $handler(db.clone(), input)
        }};
    }
    // 書く操作は別の task で commit まで走らせる（[`detached`]）。
    macro_rules! with_db_write {
        ($handler:path) => {{
            let db = db.clone();
            move |input| detached($handler(db.clone(), input))
        }};
    }
    // 頼みは、判じの前に計測と見回りの心拍も読む。
    let ask_permit = {
        let (db, metrics, patrol) = (db.clone(), metrics.clone(), patrol.clone());
        move |input| {
            detached(queue::ask_permit(
                db.clone(),
                metrics.clone(),
                patrol.clone(),
                input,
            ))
        }
    };
    let generated = ResourceScheduler::builder(ResourceSchedulerConfig::builder().build())
        .get_health(move |input| get_health(patrol.clone(), input))
        .get_state(move |input| state::get_state(metrics.clone(), input))
        .get_lines(with_db!(lines::get_lines))
        .put_lines(with_db_write!(lines::put_lines))
        .place_permit(with_db_write!(permits::place_permit))
        .list_permits(with_db!(permits::list_permits))
        .remove_permit(with_db_write!(permits::remove_permit))
        .begin_run(with_db_write!(runs::begin_run))
        .begin_shot(with_db_write!(runs::begin_shot))
        .beat_run(with_db_write!(runs::beat_run))
        .end_run(with_db_write!(runs::end_run))
        .report_gone(with_db_write!(runs::report_gone))
        .list_runs(with_db!(runs::list_runs))
        .list_notices(with_db!(notices::list_notices))
        .take_notice(with_db_write!(notices::take_notice))
        .ask_permit(ask_permit)
        .withdraw_ask(with_db_write!(queue::withdraw_ask))
        .list_asks(with_db!(queue::list_asks))
        .get_scope(with_db!(queue::get_scope))
        .put_scope(with_db_write!(queue::put_scope))
        .set_auto(with_db_write!(queue::set_auto))
        .get_manual(with_db!(mode::get_manual))
        .set_manual(with_db_write!(mode::set_manual))
        .export_records(with_db!(records::export_records))
        .import_records(with_db_write!(records::import_records))
        .import_hand_asks(with_db_write!(hand::import_hand_asks))
        .list_history(with_db!(hand::list_history))
        .replay_hand_asks(with_db!(hand::replay_hand_asks))
        .build()
        .expect("どの操作にも handler がある");
    Router::new()
        .fallback_service(Generated::new(generated))
        .layer(middleware::from_fn(guard::limit))
        .layer(middleware::from_fn_with_state(timeout, guard::timeout))
        .layer(middleware::from_fn(guard::guard))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        // 一番外に置く。guard が断った答えにも付く。
        .layer(middleware::from_fn(guard::stamp))
}

/// 書く操作を別の task で走らせ、その終わりを待つ。守りの層の時間切れ（[`REQUEST_TIMEOUT`]）が待つのをやめても、task は
/// commit まで走るので、書き込みが transaction の途中で捨てられない。そのため、書く操作の 503 は「書けたか分からない」
/// （送り直す前に読んで確かめる）。
pub(crate) async fn detached<T, E>(
    work: impl std::future::Future<Output = Result<T, E>> + Send + 'static,
) -> Result<T, E>
where
    T: Send + 'static,
    E: From<errors::Failure> + Send + 'static,
{
    match tokio::spawn(work).await {
        Ok(result) => result,
        Err(e) => Err(errors::Failure::internal("task", &e).into()),
    }
}

async fn get_health(
    patrol: Arc<Patrol>,
    _input: resource_scheduler_sdk::input::GetHealthInput,
) -> Result<GetHealthOutput, GetHealthError> {
    let now_ms = db::now_millis();
    let status = if patrol.fresh(now_ms) {
        "ok"
    } else {
        "patrolStale"
    };
    Ok(GetHealthOutput {
        status: status.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        patrolled: patrol
            .done_ms()
            .map(aws_smithy_types::DateTime::from_millis),
        now: aws_smithy_types::DateTime::from_millis(now_ms),
    })
}
