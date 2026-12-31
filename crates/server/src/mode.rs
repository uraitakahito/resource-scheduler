//! 「手の道の間」: 環境の受け持ちが、判じを host の file の仕組み（手の道）へ切り替えている間の状態。
//!
//! この間、resource-scheduler は割り当ても回も頼みも書かない（読む操作にだけ応える）。書く操作は、
//! 書く接続を取った後に [`ensure_service`] で確かめる（書く接続は 1 本なので、切り替えと書き込みが入れ違わない）。
//! 状態は DB に持つので、止めて起こし直しても「手の道の間」のまま起きる。
use std::sync::Arc;

use resource_scheduler_sdk::error::{GetManualError, SetManualError};
use resource_scheduler_sdk::input::{GetManualInput, SetManualInput};
use resource_scheduler_sdk::output::{GetManualOutput, SetManualOutput};
use sqlx::{Sqlite, SqliteConnection};

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::permits::one_line;

/// settings の名。
const NAME: &str = "manual";

/// settings の名: 「手の道の間」を最後に外した時刻（ミリ秒の数の字）。見回りが、回の心拍の欠けを数え始める
/// 時刻に使う（手の道の間は心拍を受けないので、その間の欠けを数えない）。
const OFF_AT: &str = "manualOffMs";

/// 「手の道の間」を最後に外した時刻（ミリ秒）。外した事が無ければ `None`。
pub(crate) async fn off_ms(
    conn: &mut SqliteConnection,
    operation: &str,
) -> Result<Option<i64>, Failure> {
    let value: Option<String> = sqlx::query_scalar("select value from settings where name = ?")
        .bind(OFF_AT)
        .fetch_optional(conn)
        .await
        .map_err(|e| Failure::db(operation, e))?;
    Ok(value.and_then(|text| text.parse().ok()))
}

/// 「手の道の間」か。
pub(crate) async fn is_manual<'e, E>(executor: E, operation: &str) -> Result<bool, Failure>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let value: Option<String> = sqlx::query_scalar("select value from settings where name = ?")
        .bind(NAME)
        .fetch_optional(executor)
        .await
        .map_err(|e| Failure::db(operation, e))?;
    Ok(value.as_deref() == Some("on"))
}

/// 書く操作の頭で呼ぶ（書く接続を取った後）: 「手の道の間」なら断る。
pub(crate) async fn ensure_service(
    conn: &mut SqliteConnection,
    operation: &str,
) -> Result<(), Failure> {
    if is_manual(conn, operation).await? {
        return Err(Failure::Manual);
    }
    Ok(())
}

pub async fn get_manual(
    db: Arc<Db>,
    _input: GetManualInput,
) -> Result<GetManualOutput, GetManualError> {
    Ok(GetManualOutput {
        manual: is_manual(db.read(), "GetManual").await?,
    })
}

pub async fn set_manual(
    db: Arc<Db>,
    input: SetManualInput,
) -> Result<SetManualOutput, SetManualError> {
    const OP: &str = "SetManual";
    let by = one_line("by", &input.by)?;
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    let was = is_manual(&mut *tx, OP).await?;
    sqlx::query(
        "insert into settings (name, value, updated_at, updated_by) values (?, ?, ?, ?)
         on conflict (name) do update set value = excluded.value,
           updated_at = excluded.updated_at, updated_by = excluded.updated_by",
    )
    .bind(NAME)
    .bind(if input.on { "on" } else { "off" })
    .bind(db::now())
    .bind(&by)
    .execute(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    if !input.on {
        sqlx::query(
            "insert into settings (name, value, updated_at, updated_by) values (?, ?, ?, ?)
             on conflict (name) do update set value = excluded.value,
               updated_at = excluded.updated_at, updated_by = excluded.updated_by",
        )
        .bind(OFF_AT)
        .bind(db::now_millis().to_string())
        .bind(db::now())
        .bind(&by)
        .execute(&mut *tx)
        .await
        .map_err(|e| Failure::db(OP, e))?;
    }
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    tracing::info!(by, on = input.on, was, "手の道の間を替えた");
    Ok(SetManualOutput {
        manual: input.on,
        was,
    })
}
