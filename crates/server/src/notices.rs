//! 知らせ（環境の受け持ちに見てほしい出来事）を控える・読む・受け取る。
//!
//! 種類は 3 つ:
//!
//! - `runOverCap`: 割り当てのいつまでを過ぎて流れていた回が、回の長さの上限を越えたので、その割り当てを空けた。
//!   固まった回で、後の割り当てが止まり続けないための上限。
//! - `askExpired`: 受け持ちの判じを待つ頼みを、長さで列から外した。
//! - `runUnknown`: 回の心拍が切れて、流れているか分からなくなった（見回りが控える）。
use std::sync::Arc;

use aws_smithy_types::DateTime;
use resource_scheduler_core::lines::Lines;
use resource_scheduler_core::run::over_cap;
use resource_scheduler_sdk::error::{ListNoticesError, TakeNoticeError};
use resource_scheduler_sdk::input::{ListNoticesInput, TakeNoticeInput};
use resource_scheduler_sdk::model::{self, NoticeKind};
use resource_scheduler_sdk::output::{ListNoticesOutput, TakeNoticeOutput};
use sqlx::{Row, Sqlite, SqliteConnection};

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::mode;
use crate::permits::{self, one_line};
use crate::queue;
use crate::runs;

/// 上限を越えた回を探して、知らせを控える（同じ回は 1 度だけ）。書く操作の transaction の中で呼ぶ。
/// 控えた数を返す。
pub(crate) async fn sweep(
    tx: &mut sqlx::Transaction<'static, Sqlite>,
    now_ms: i64,
    lines: &Lines,
    operation: &str,
) -> Result<usize, Failure> {
    let late = runs::past_their_permit(tx, now_ms, operation).await?;
    let mut written = 0;
    for run in late
        .iter()
        .filter(|run| over_cap(now_ms, &run.past(), lines))
    {
        sqlx::query(
            "insert into notices (kind, at_ms, key, run_id, permit_id, created_at)
             values ('runOverCap', ?, ?, ?, ?, ?)",
        )
        .bind(now_ms)
        .bind(run.key())
        .bind(run.id())
        .bind(run.permit_id())
        .bind(db::now())
        .execute(&mut **tx)
        .await
        .map_err(|e| Failure::db(operation, e))?;
        tracing::warn!(
            run = run.id(),
            key = run.key(),
            permit = run.permit_id(),
            "回が長さの上限を越えたので、割り当てを空けた"
        );
        written += 1;
    }
    Ok(written)
}

/// 受け持ちの判じを待ったまま、長さで列から外した頼みの知らせを控える。
pub(crate) async fn ask_expired(
    conn: &mut SqliteConnection,
    now_ms: i64,
    key: &str,
    ask: &str,
    operation: &str,
) -> Result<(), Failure> {
    sqlx::query(
        "insert into notices (kind, at_ms, key, ask_id, created_at)
         values ('askExpired', ?, ?, ?, ?)",
    )
    .bind(now_ms)
    .bind(key)
    .bind(ask)
    .bind(db::now())
    .execute(conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    tracing::warn!(ask, key, "受け持ちの判じを待つ頼みを、長さで列から外した");
    Ok(())
}

pub async fn list_notices(
    db: Arc<Db>,
    _input: ListNoticesInput,
) -> Result<ListNoticesOutput, ListNoticesError> {
    const OP: &str = "ListNotices";
    let mut conn = db.read().acquire().await.map_err(|e| Failure::db(OP, e))?;
    let rows = sqlx::query(
        "select id, kind, at_ms, key, run_id, permit_id, ask_id from notices
         where taken_at is null order by id",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    let mut notices = Vec::with_capacity(rows.len());
    for row in &rows {
        notices.push(read(&mut conn, row, OP).await?);
    }
    Ok(ListNoticesOutput {
        notices,
        now: DateTime::from_millis(db::now_millis()),
    })
}

/// 知らせの 1 行を、回と割り当てを添えた API の形にする。
async fn read(
    conn: &mut SqliteConnection,
    row: &sqlx::sqlite::SqliteRow,
    operation: &str,
) -> Result<model::Notice, Failure> {
    let get = |e| Failure::db(operation, e);
    let run_id: Option<String> = row.try_get("run_id").map_err(get)?;
    let permit_id: Option<i64> = row.try_get("permit_id").map_err(get)?;
    let run = match &run_id {
        Some(id) => runs::model_of(&mut *conn, id, operation).await?,
        None => None,
    };
    let permit = match permit_id {
        Some(id) => permits::model_of(&mut *conn, id, operation).await?,
        None => None,
    };
    let ask_id: Option<String> = row.try_get("ask_id").map_err(get)?;
    let ask = match &ask_id {
        Some(id) => queue::model_of(&mut *conn, id, operation).await?,
        None => None,
    };
    let kind: String = row.try_get("kind").map_err(get)?;
    Ok(model::Notice {
        id: row.try_get("id").map_err(get)?,
        kind: match kind.as_str() {
            "askExpired" => NoticeKind::AskExpired,
            "runUnknown" => NoticeKind::RunUnknown,
            _ => NoticeKind::RunOverCap,
        },
        at: DateTime::from_millis(row.try_get("at_ms").map_err(get)?),
        key: row.try_get("key").map_err(get)?,
        run,
        permit,
        ask,
    })
}

pub async fn take_notice(
    db: Arc<Db>,
    input: TakeNoticeInput,
) -> Result<TakeNoticeOutput, TakeNoticeError> {
    const OP: &str = "TakeNotice";
    let by = one_line("by", &input.by)?;
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    let done = sqlx::query(
        "update notices set taken_at = ?, taken_by = ? where id = ? and taken_at is null",
    )
    .bind(db::now())
    .bind(&by)
    .bind(input.id)
    .execute(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    let taken = done.rows_affected() > 0;
    if taken {
        tracing::info!(id = input.id, by, "知らせを受け取った");
    }
    Ok(TakeNoticeOutput { taken })
}
