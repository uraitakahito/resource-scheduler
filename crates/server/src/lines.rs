//! 線の値の組を覚える所。
//!
//! 正は呼ぶ側（roster）の定数。初めて受けた組を覚え、判じる操作は、覚えた組と違う値の呼びを断る
//! （呼ぶ者ごとに違う値で判じない）。覚えた組を替えるのは `PutLines`（DevOps が、値を替えたバージョンを入れた時に呼ぶ）。
use std::sync::Arc;

use resource_scheduler_core::lines::{Lines, PAIR_RUN_MINUTES};
use resource_scheduler_sdk::error::{GetLinesError, PutLinesError};
use resource_scheduler_sdk::input::{GetLinesInput, PutLinesInput};
use resource_scheduler_sdk::model;
use resource_scheduler_sdk::output::{GetLinesOutput, PutLinesOutput};
use serde_json::{Map, Value};
use sqlx::{Sqlite, Transaction};

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::mode;

/// 設定の表の名。
const NAME: &str = "lines";

/// 受ける `lightMax` の値。重ねてよいかの式（重なる相手がちょうど `lightMax - 1` 個）は、今の roster と同じ式で、
/// 2 のほかの値では名と違う動きになる。ほかの値を受けるのは、式を直す時。
const LIGHT_MAX: i32 = 2;

/// API の形から読む。負の値と 0 は引数の誤り。`lightMax` は [`LIGHT_MAX`] だけ。
pub fn from_model(lines: &model::Lines) -> Result<Lines, Failure> {
    if lines.light_max >= 1 && lines.light_max != LIGHT_MAX {
        return Err(Failure::invalid(format!(
            "lines.lightMax は {LIGHT_MAX} にする（ほかの値は扱わない）"
        )));
    }
    let read = |name: &str, value: i32| {
        u32::try_from(value)
            .ok()
            .filter(|v| *v >= 1)
            .ok_or_else(|| Failure::invalid(format!("lines.{name} は 1 以上にする")))
    };
    Ok(Lines {
        max_minutes: read("maxMinutes", lines.max_minutes)?,
        max_ahead_hours: read("maxAheadHours", lines.max_ahead_hours)?,
        load_limit: read("loadLimit", lines.load_limit)?,
        short_seconds: read("shortSeconds", lines.short_seconds)?,
        short_window_minutes: read("shortWindowMinutes", lines.short_window_minutes)?,
        short_count: read("shortCount", lines.short_count)?,
        short_load: read("shortLoad", lines.short_load)?,
        hand_limit: read("handLimit", lines.hand_limit)?,
        running_max_minutes: read("runningMaxMinutes", lines.running_max_minutes)?,
        light_max: read("lightMax", lines.light_max)?,
        light_load: read("lightLoad", lines.light_load)?,
        light_stop_load: read("lightStopLoad", lines.light_stop_load)?,
        light_run_seconds: read("lightRunSeconds", lines.light_run_seconds)?,
        max_runs: read("maxRuns", lines.max_runs)?,
        per30_minutes: read("per30Minutes", lines.per30_minutes)?,
        blender_run_seconds: read("blenderRunSeconds", lines.blender_run_seconds)?,
        // 必須でない欄（local-91 の C）。前のバージョンの呼ぶ側の組には無いので、無ければ既定で読む。
        pair_run_minutes: lines
            .pair_run_minutes
            .map_or(Ok(PAIR_RUN_MINUTES), |value| read("pairRunMinutes", value))?,
    })
}

/// API の形にする。
pub fn to_model(lines: &Lines) -> model::Lines {
    let int = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
    model::Lines {
        max_minutes: int(lines.max_minutes),
        max_ahead_hours: int(lines.max_ahead_hours),
        load_limit: int(lines.load_limit),
        short_seconds: int(lines.short_seconds),
        short_window_minutes: int(lines.short_window_minutes),
        short_count: int(lines.short_count),
        short_load: int(lines.short_load),
        hand_limit: int(lines.hand_limit),
        running_max_minutes: int(lines.running_max_minutes),
        light_max: int(lines.light_max),
        light_load: int(lines.light_load),
        light_stop_load: int(lines.light_stop_load),
        light_run_seconds: int(lines.light_run_seconds),
        max_runs: int(lines.max_runs),
        per30_minutes: int(lines.per30_minutes),
        blender_run_seconds: int(lines.blender_run_seconds),
        pair_run_minutes: Some(int(lines.pair_run_minutes)),
    }
}

fn to_json(lines: &Lines) -> String {
    let map: Map<String, Value> = lines
        .fields()
        .into_iter()
        .map(|(name, value)| (name.to_owned(), Value::from(value)))
        .collect();
    Value::Object(map).to_string()
}

/// 覚えた字に無い欄が在れば読めない（`None`）。DB を使い始めた後に欄を足す時は、移行で覚えた組に欄を足すか、
/// ここで無い欄を既定の値で読む（足さないと、線の値を読む操作が全て中の失敗になる）。
fn from_json(text: &str) -> Option<Lines> {
    let value: Value = serde_json::from_str(text).ok()?;
    let read = |name: &str| u32::try_from(value.get(name)?.as_u64()?).ok();
    Some(Lines {
        max_minutes: read("maxMinutes")?,
        max_ahead_hours: read("maxAheadHours")?,
        load_limit: read("loadLimit")?,
        short_seconds: read("shortSeconds")?,
        short_window_minutes: read("shortWindowMinutes")?,
        short_count: read("shortCount")?,
        short_load: read("shortLoad")?,
        hand_limit: read("handLimit")?,
        running_max_minutes: read("runningMaxMinutes")?,
        light_max: read("lightMax")?,
        light_load: read("lightLoad")?,
        light_stop_load: read("lightStopLoad")?,
        light_run_seconds: read("lightRunSeconds")?,
        max_runs: read("maxRuns")?,
        per30_minutes: read("per30Minutes")?,
        blender_run_seconds: read("blenderRunSeconds")?,
        // 0.6.0 で足した欄。前のバージョンが覚えた組には無いので、既定で読む（前のバージョンの組と照らすと、既定と同じなら合う）。
        pair_run_minutes: read("pairRunMinutes").unwrap_or(PAIR_RUN_MINUTES),
    })
}

/// 覚えている組を読む。覚えた字が読めなければ、中の失敗（黙って覚え直さない）。
pub(crate) async fn stored<'e, E>(executor: E, operation: &str) -> Result<Option<Lines>, Failure>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let text: Option<String> = sqlx::query_scalar("select value from settings where name = ?")
        .bind(NAME)
        .fetch_optional(executor)
        .await
        .map_err(|e| Failure::db(operation, e))?;
    match text {
        None => Ok(None),
        Some(text) => from_json(&text)
            .map(Some)
            .ok_or_else(|| Failure::internal(operation, &"覚えた線の値の組を読めない")),
    }
}

async fn store(
    tx: &mut Transaction<'static, Sqlite>,
    lines: &Lines,
    by: &str,
    operation: &str,
) -> Result<(), Failure> {
    sqlx::query(
        "insert into settings (name, value, updated_at, updated_by) values (?, ?, ?, ?)
         on conflict (name) do update set value = excluded.value,
           updated_at = excluded.updated_at, updated_by = excluded.updated_by",
    )
    .bind(NAME)
    .bind(to_json(lines))
    .bind(db::now())
    .bind(by)
    .execute(&mut **tx)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    Ok(())
}

/// 判じる操作の頭で呼ぶ: 受けた組が、覚えた組と同じかを見る。まだ覚えていなければ、受けた組を覚える。
pub async fn agree(
    tx: &mut Transaction<'static, Sqlite>,
    given: &Lines,
    by: &str,
    operation: &str,
) -> Result<(), Failure> {
    match stored(&mut **tx, operation).await? {
        None => store(tx, given, by, operation).await,
        Some(known) if known == *given => Ok(()),
        Some(known) => Err(Failure::Lines(format!(
            "線の値の組が、覚えた組と違います（違う欄: {}）。値を替えたバージョンを入れたなら、DevOps が PutLines で替えます",
            known.differing(given).join("・")
        ))),
    }
}

pub async fn get_lines(
    db: Arc<Db>,
    _input: GetLinesInput,
) -> Result<GetLinesOutput, GetLinesError> {
    let lines = stored(db.read(), "GetLines").await?;
    Ok(GetLinesOutput {
        lines: lines.as_ref().map(to_model),
    })
}

pub async fn put_lines(db: Arc<Db>, input: PutLinesInput) -> Result<PutLinesOutput, PutLinesError> {
    const OP: &str = "PutLines";
    let lines = from_model(&input.lines)?;
    let by = crate::permits::one_line("by", &input.by)?;
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    store(&mut tx, &lines, &by, OP).await?;
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    tracing::info!(by, "線の値の組を替えた");
    Ok(PutLinesOutput {
        lines: to_model(&lines),
    })
}
