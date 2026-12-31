//! 割り当てを置く・読む・消す。
//!
//! 置く時の重なりの判じ（[`resource_scheduler_core::permit::place`]）と書き込みは、1 つの transaction でする
//! （書く接続は 1 本なので、同じ時に 2 つ届いても、後の者は先の者が置いた割り当てを見て判じる）。
use std::sync::Arc;

use aws_smithy_types::DateTime;
use resource_scheduler_core::permit::{Ask, Kind, Placed, Slot, place};
use resource_scheduler_core::run::Held;
use resource_scheduler_sdk::error::{ListPermitsError, PlacePermitError, RemovePermitError};
use resource_scheduler_sdk::input::{ListPermitsInput, PlacePermitInput, RemovePermitInput};
use resource_scheduler_sdk::model::{self, PlaceOutcome, RemoveHow};
use resource_scheduler_sdk::output::{ListPermitsOutput, PlacePermitOutput, RemovePermitOutput};
use sqlx::{Row, Sqlite};

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::lines;

/// 名（`by`・`project`）の長さの上限。
const NAME_MAX: usize = 200;
/// 「何を」の長さの上限。
const WHAT_MAX: usize = 1000;

/// DB の割り当ての 1 行。
#[derive(Clone, Debug)]
pub(crate) struct Stored {
    pub(crate) id: i64,
    pub(crate) key: String,
    project: String,
    what: String,
    from: i64,
    until: i64,
    light: bool,
    raw: bool,
    holds_pushes: bool,
    kinds: Vec<Kind>,
    runs: Option<i64>,
    per30: Option<i64>,
}

/// 読む欄の並び（SQL の字に埋める。SQL は字の定数だけで組む）。
macro_rules! columns {
    () => {
        "id, key, project, what, from_at, until_at, light, raw, holds_pushes, kinds, runs, per30"
    };
}

impl Stored {
    fn read(row: &sqlx::sqlite::SqliteRow) -> Result<Stored, sqlx::Error> {
        let kinds: String = row.try_get("kinds")?;
        Ok(Stored {
            id: row.try_get("id")?,
            key: row.try_get("key")?,
            project: row.try_get("project")?,
            what: row.try_get("what")?,
            from: row.try_get("from_at")?,
            until: row.try_get("until_at")?,
            light: row.try_get("light")?,
            raw: row.try_get("raw")?,
            holds_pushes: row.try_get("holds_pushes")?,
            kinds: kinds.split(',').filter_map(Kind::parse).collect(),
            runs: row.try_get("runs")?,
            per30: row.try_get("per30")?,
        })
    }

    fn slot(&self) -> Slot {
        Slot {
            id: self.id,
            key: self.key.clone(),
            from: self.from,
            until: self.until,
            light: self.light,
        }
    }

    /// 回の判じに使う形。
    pub(crate) fn held(&self) -> Held {
        Held {
            id: self.id,
            key: self.key.clone(),
            from: self.from,
            until: self.until,
            light: self.light,
            kinds: self.kinds.clone(),
            runs: self.runs,
            per30: self.per30,
        }
    }

    pub(crate) fn model(&self) -> model::Permit {
        let count = |value: Option<i64>| value.and_then(|v| i32::try_from(v).ok());
        model::Permit {
            id: self.id,
            key: self.key.clone(),
            project: self.project.clone(),
            what: self.what.clone(),
            from: DateTime::from_secs(self.from),
            until: DateTime::from_secs(self.until),
            light: self.light,
            raw: self.raw,
            holds_pushes: self.holds_pushes,
            kinds: self.kinds.iter().map(|kind| kind_model(*kind)).collect(),
            runs: count(self.runs),
            per30: count(self.per30),
        }
    }
}

fn kind_model(kind: Kind) -> model::Kind {
    match kind {
        Kind::Cargo => model::Kind::Cargo,
        Kind::Vitest => model::Kind::Vitest,
        Kind::Playwright => model::Kind::Playwright,
        Kind::Image => model::Kind::Image,
        Kind::Script => model::Kind::Script,
        Kind::Blender => model::Kind::Blender,
    }
}

pub(crate) fn kind_core(kind: &model::Kind) -> Kind {
    match kind {
        model::Kind::Cargo => Kind::Cargo,
        model::Kind::Vitest => Kind::Vitest,
        model::Kind::Playwright => Kind::Playwright,
        model::Kind::Image => Kind::Image,
        model::Kind::Script => Kind::Script,
        model::Kind::Blender => Kind::Blender,
    }
}

/// 1 行の名（空でなく、改行を含まず、長すぎない）。前後の空白は落とす。
pub(crate) fn one_line(name: &str, text: &str) -> Result<String, Failure> {
    let text = text.trim();
    if text.is_empty() || text.contains(['\n', '\r']) || text.chars().count() > NAME_MAX {
        return Err(Failure::invalid(format!(
            "{name} は、改行を含まない 1 字から {NAME_MAX} 字の 1 行にする"
        )));
    }
    Ok(text.to_owned())
}

/// 効いている割り当て（消していなくて、いつまでが `now` より後）。始まりの順。
pub(crate) async fn live<'e, E>(
    executor: E,
    now: i64,
    operation: &str,
) -> Result<Vec<Stored>, Failure>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let rows = sqlx::query(concat!(
        "select ",
        columns!(),
        " from permits where removed_at is null and until_at > ? order by from_at, id"
    ))
    .bind(now)
    .fetch_all(executor)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    rows.iter()
        .map(Stored::read)
        .collect::<Result<_, _>>()
        .map_err(|e| Failure::db(operation, e))
}

/// 番号の割り当て（消した物・過ぎた物も）。
pub(crate) async fn find<'e, E>(
    executor: E,
    id: i64,
    operation: &str,
) -> Result<Option<Stored>, Failure>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let row = sqlx::query(concat!("select ", columns!(), " from permits where id = ?"))
        .bind(id)
        .fetch_optional(executor)
        .await
        .map_err(|e| Failure::db(operation, e))?;
    row.as_ref()
        .map(Stored::read)
        .transpose()
        .map_err(|e| Failure::db(operation, e))
}

pub async fn place_permit(
    db: Arc<Db>,
    input: PlacePermitInput,
) -> Result<PlacePermitOutput, PlacePermitError> {
    const OP: &str = "PlacePermit";
    let lines = lines::from_model(&input.lines)?;
    let by = one_line("by", &input.by)?;
    let project = one_line("project", &input.project)?;
    if input.what.chars().count() > WHAT_MAX {
        return Err(Failure::invalid(format!("what は {WHAT_MAX} 字まで")).into());
    }
    let mut kinds: Vec<Kind> = input.kinds.iter().flatten().map(kind_core).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let ask = Ask {
        key: input.key,
        what: input.what.trim().to_owned(),
        minutes: i64::from(input.minutes),
        start: input.start.map(|at| at.secs()),
        light: input.light.unwrap_or(false),
        raw: input.raw.unwrap_or(false),
        holds_pushes: input.holds_pushes.unwrap_or(false),
        kinds,
        runs: input.runs.map(i64::from),
        per30: input.per30.map(i64::from),
        load1: input.load1,
    };

    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    lines::agree(&mut tx, &lines, &by, OP).await?;
    // 今は、書く接続を取った後に読む（待っている間に進んだ時刻で判じない）。
    let now = db::now_secs();
    let held = live(&mut *tx, now, OP).await?;
    let slots: Vec<Slot> = held.iter().map(Stored::slot).collect();
    let placed = place(now, &slots, &ask, &lines).map_err(|refused| Failure::invalid(refused.0))?;
    let pick = |ids: &[i64]| -> Vec<model::Permit> {
        held.iter()
            .filter(|stored| ids.contains(&stored.id))
            .map(Stored::model)
            .collect()
    };
    let output = match placed {
        Placed::Yes { from, until } => {
            let kinds_text = ask
                .kinds
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let id: i64 = sqlx::query_scalar(
                "insert into permits (key, project, what, from_at, until_at, light, raw, holds_pushes,
                   kinds, runs, per30, created_at, created_by)
                 values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) returning id",
            )
            .bind(&ask.key)
            .bind(&project)
            .bind(&ask.what)
            .bind(from)
            .bind(until)
            .bind(ask.light)
            .bind(ask.raw)
            .bind(ask.holds_pushes)
            .bind(&kinds_text)
            .bind(ask.runs)
            .bind(ask.per30)
            .bind(db::now())
            .bind(&by)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| Failure::db(OP, e))?;
            let stored = Stored {
                id,
                key: ask.key.clone(),
                project,
                what: ask.what.clone(),
                from,
                until,
                light: ask.light,
                raw: ask.raw,
                holds_pushes: ask.holds_pushes,
                kinds: ask.kinds.clone(),
                runs: ask.runs,
                per30: ask.per30,
            };
            tracing::info!(
                id,
                key = ask.key,
                from,
                until,
                light = ask.light,
                by,
                "割り当てを置いた"
            );
            PlacePermitOutput {
                outcome: PlaceOutcome::Placed,
                permit: Some(stored.model()),
                holding: Vec::new(),
                free: None,
                now: DateTime::from_secs(now),
            }
        }
        Placed::Busy { holding, free } => PlacePermitOutput {
            outcome: PlaceOutcome::Busy,
            permit: None,
            holding: pick(&holding),
            free: Some(DateTime::from_secs(free)),
            now: DateTime::from_secs(now),
        },
        Placed::Load { holding, .. } => PlacePermitOutput {
            outcome: PlaceOutcome::Load,
            permit: None,
            holding: pick(&holding),
            free: None,
            now: DateTime::from_secs(now),
        },
    };
    // 置かなかった時も commit する（初めて受けた線の値の組を覚えるため）。
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    Ok(output)
}

pub async fn list_permits(
    db: Arc<Db>,
    _input: ListPermitsInput,
) -> Result<ListPermitsOutput, ListPermitsError> {
    let now = db::now_secs();
    let held = live(db.read(), now, "ListPermits").await?;
    Ok(ListPermitsOutput {
        permits: held.iter().map(Stored::model).collect(),
        now: DateTime::from_secs(now),
    })
}

pub async fn remove_permit(
    db: Arc<Db>,
    input: RemovePermitInput,
) -> Result<RemovePermitOutput, RemovePermitError> {
    const OP: &str = "RemovePermit";
    let by = one_line("by", &input.by)?;
    let key = one_line("key", &input.key)?;
    let from = input.from.secs();
    let how = match input.how {
        RemoveHow::End => "end",
        RemoveHow::Cancel => "cancel",
    };
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    let now = db::now_secs();
    // end は始まった割り当て（始まりが今以前）だけ、cancel はまだ始まっていない割り当てだけ。
    // いつまでを過ぎた割り当ては消さない（効いている割り当ての中からだけ消す。今の roster と同じ）。
    let started = how == "end";
    let rows = sqlx::query(concat!(
        "update permits set removed_at = ?, removed_how = ?, removed_by = ?
         where removed_at is null and until_at > ? and key = ? and from_at = ? and (from_at <= ?) = ?
         returning ",
        columns!()
    ))
    .bind(db::now())
    .bind(how)
    .bind(&by)
    .bind(now)
    .bind(&key)
    .bind(from)
    .bind(now)
    .bind(started)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    let removed = rows
        .first()
        .map(Stored::read)
        .transpose()
        .map_err(|e| Failure::db(OP, e))?;
    let others = if removed.is_some() {
        Vec::new()
    } else {
        live(&mut *tx, now, OP)
            .await?
            .iter()
            .filter(|stored| stored.key == key)
            .map(Stored::model)
            .collect()
    };
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    if let Some(stored) = &removed {
        tracing::info!(id = stored.id, key, from, how, by, "割り当てを消した");
    }
    Ok(RemovePermitOutput {
        removed: removed.is_some(),
        permit: removed.as_ref().map(Stored::model),
        others,
    })
}
