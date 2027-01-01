//! 割り当てを置く・読む・消す。
//!
//! 置く時の重なりの判じ（[`resource_scheduler_core::permit::place`]）と書き込みは、1 つの transaction でする
//! （書く接続は 1 本なので、同じ時に 2 つ届いても、後の者は先の者が置いた割り当てを見て判じる）。
use std::sync::Arc;

use aws_smithy_types::DateTime;
use resource_scheduler_core::lines::Lines;
use resource_scheduler_core::permit::{Ask, Kind, Placed, Slot, place};
use resource_scheduler_core::run::{Held, Past, cap_secs, held_until};
use resource_scheduler_sdk::error::{ListPermitsError, PlacePermitError, RemovePermitError};
use resource_scheduler_sdk::input::{ListPermitsInput, PlacePermitInput, RemovePermitInput};
use resource_scheduler_sdk::model::{self, PlaceOutcome, RemoveHow};
use resource_scheduler_sdk::output::{ListPermitsOutput, PlacePermitOutput, RemovePermitOutput};
use sqlx::{Row, Sqlite, SqliteConnection};

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::lines;
use crate::mode;
use crate::notices;
use crate::queue;
use crate::runs;

/// 名（`by`・`project`）の長さの上限。
const NAME_MAX: usize = 200;
/// 「何を」の長さの上限。
pub(crate) const WHAT_MAX: usize = 1000;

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
    pair: bool,
    raw: bool,
    holds_pushes: bool,
    kinds: Vec<Kind>,
    runs: Option<i64>,
    per30: Option<i64>,
    /// いつまでの後も、流れている回が在るので空けない時刻（DB の欄でなく、読んだ後に計算して入れる）。
    held_until: Option<i64>,
    /// 内で流れている軽い形の外の回の、上限の終わり（DB の欄でなく、読んだ後に計算して入れる。local-91 の C）。
    unshaped_until: Option<i64>,
}

/// 読む欄の並び（SQL の字に埋める。SQL は字の定数だけで組む）。
macro_rules! columns {
    () => {
        "id, key, project, what, from_at, until_at, light, pair, raw, holds_pushes, kinds, runs, per30"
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
            pair: row.try_get("pair")?,
            raw: row.try_get("raw")?,
            holds_pushes: row.try_get("holds_pushes")?,
            kinds: kinds.split(',').filter_map(Kind::parse).collect(),
            runs: row.try_get("runs")?,
            per30: row.try_get("per30")?,
            held_until: None,
            unshaped_until: None,
        })
    }

    /// 始まり（秒）。
    pub(crate) fn starts(&self) -> i64 {
        self.from
    }

    pub(crate) fn slot(&self) -> Slot {
        Slot {
            id: self.id,
            key: self.key.clone(),
            from: self.from,
            until: self.until,
            light: self.light,
            pair: self.pair,
            kinds: self.kinds.clone(),
            held_until: self.held_until,
            unshaped_until: self.unshaped_until,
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
            pair: self.pair,
            kinds: self.kinds.clone(),
            runs: self.runs,
            per30: self.per30,
            held_until: self.held_until,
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
            pair: self.pair,
            raw: self.raw,
            holds_pushes: self.holds_pushes,
            kinds: self.kinds.iter().map(|kind| kind_model(*kind)).collect(),
            runs: count(self.runs),
            per30: count(self.per30),
            held_until: self.held_until.map(DateTime::from_secs),
        }
    }
}

pub(crate) fn kind_model(kind: Kind) -> model::Kind {
    match kind {
        Kind::Cargo => model::Kind::Cargo,
        Kind::Vitest => model::Kind::Vitest,
        Kind::Playwright => model::Kind::Playwright,
        Kind::Image => model::Kind::Image,
        Kind::Script => model::Kind::Script,
        Kind::Blender => model::Kind::Blender,
        Kind::Shot => model::Kind::Shot,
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
        model::Kind::Shot => Kind::Shot,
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

/// 空けていない割り当て（始まりの順）: [`live`] の物と、いつまでを過ぎても、流れている回が在るので空けない物
/// （[`held_until`]。回の長さの上限まで）。線の値をまだ覚えていなければ（`lines` が無ければ）、[`live`] と同じ。
pub(crate) async fn holding(
    conn: &mut SqliteConnection,
    now_ms: i64,
    lines: Option<&Lines>,
    operation: &str,
) -> Result<Vec<Stored>, Failure> {
    let now = now_ms / 1000;
    let Some(lines) = lines else {
        return live(conn, now, operation).await;
    };
    let rows = sqlx::query(concat!(
        "select ",
        columns!(),
        " from permits
          where removed_at is null
            and (until_at > ? or id in (
              select permit_id from runs
              where mode = 'permit' and permit_id is not null and (ended_ms is null or stuck = 1)))
          order by from_at, id"
    ))
    .bind(now)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    let mut permits: Vec<Stored> = rows
        .iter()
        .map(Stored::read)
        .collect::<Result<_, _>>()
        .map_err(|e| Failure::db(operation, e))?;
    let open: Vec<Past> = runs::open_in_permits(conn, operation)
        .await?
        .iter()
        .map(runs::Stored::past)
        .collect();
    for permit in &mut permits {
        permit.held_until = held_until(now_ms, permit.id, permit.until, &open, lines)
            .filter(|held| *held > permit.until);
        permit.unshaped_until = unshaped_until(now_ms, permit.id, &open, lines);
    }
    permits.retain(|permit| permit.until > now || permit.held_until.is_some());
    Ok(permits)
}

/// 割り当て `permit` の内で流れている、軽い形の外の回の上限の終わり（秒。いちばん遅い物）。無ければ `None`
/// （名指しの割り当ての上に 2 つ目を置く時に見る。local-91 の C）。
fn unshaped_until(now_ms: i64, permit: i64, open: &[Past], lines: &Lines) -> Option<i64> {
    open.iter()
        .filter(|run| run.permit == Some(permit) && !run.light && !run.shaped)
        .map(|run| run.at_ms / 1000 + cap_secs(run, lines))
        .filter(|until| *until * 1000 > now_ms)
        .max()
}

/// 番号の割り当てを、API の形で読む（消した物・過ぎた物も）。
pub(crate) async fn model_of(
    conn: &mut SqliteConnection,
    id: i64,
    operation: &str,
) -> Result<Option<model::Permit>, Failure> {
    Ok(find(conn, id, operation).await?.as_ref().map(Stored::model))
}

/// 割り当ての行を書く（判じた後に呼ぶ）。
pub(crate) async fn insert(
    conn: &mut SqliteConnection,
    ask: &Ask,
    project: &str,
    from: i64,
    until: i64,
    by: &str,
    operation: &str,
) -> Result<Stored, Failure> {
    let kinds_text = ask
        .kinds
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let id: i64 = sqlx::query_scalar(
        "insert into permits (key, project, what, from_at, until_at, light, pair, raw, holds_pushes,
           kinds, runs, per30, created_at, created_by)
         values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) returning id",
    )
    .bind(&ask.key)
    .bind(project)
    .bind(&ask.what)
    .bind(from)
    .bind(until)
    .bind(ask.light)
    .bind(ask.pair)
    .bind(ask.raw)
    .bind(ask.holds_pushes)
    .bind(&kinds_text)
    .bind(ask.runs)
    .bind(ask.per30)
    .bind(db::now())
    .bind(by)
    .fetch_one(conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    Ok(Stored {
        id,
        key: ask.key.clone(),
        project: project.to_owned(),
        what: ask.what.clone(),
        from,
        until,
        light: ask.light,
        pair: ask.pair,
        raw: ask.raw,
        holds_pushes: ask.holds_pushes,
        kinds: ask.kinds.clone(),
        runs: ask.runs,
        per30: ask.per30,
        held_until: None,
        unshaped_until: None,
    })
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
    let ask_id = input.ask_id.as_deref().map(queue::ask_id).transpose()?;
    let ask = Ask {
        key: input.key,
        what: input.what.trim().to_owned(),
        minutes: i64::from(input.minutes),
        start: input.start.map(|at| at.secs()),
        light: input.light.unwrap_or(false),
        pair: input.pair.unwrap_or(false),
        raw: input.raw.unwrap_or(false),
        holds_pushes: input.holds_pushes.unwrap_or(false),
        kinds,
        runs: input.runs.map(i64::from),
        per30: input.per30.map(i64::from),
        load1: input.load1,
    };

    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    lines::agree(&mut tx, &lines, &by, OP).await?;
    // 今は、書く接続を取った後に読む（待っている間に進んだ時刻で判じない）。
    let now_ms = db::now_millis();
    let now = now_ms / 1000;
    // 回の長さの上限を越えた回は、先に知らせを控える（その回の割り当ては、もう空いている物として読む）。
    notices::sweep(&mut tx, now_ms, &lines, OP).await?;
    // 受け持ちが名指した頼みは、今見ている頼みなので、下の片付けで長さで外さない。待っていない頼みなら断る。
    if let Some(ask_id) = &ask_id {
        queue::seen_by_keeper(&mut tx, ask_id, &ask.key, now_ms, OP).await?;
    }
    // 聞きに来なくなった頼みと、受け取りの印の無い自動の割り当てを、先に片付ける。
    queue::sweep(&mut tx, now_ms, OP).await?;
    let held = holding(&mut tx, now_ms, Some(&lines), OP).await?;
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
            let stored = insert(&mut tx, &ask, &project, from, until, &by, OP).await?;
            if let Some(ask_id) = &ask_id {
                queue::placed_by_keeper(&mut tx, ask_id, &ask.key, stored.id, now_ms, OP).await?;
            }
            tracing::info!(
                id = stored.id,
                key = ask.key,
                from,
                until,
                light = ask.light,
                pair = ask.pair,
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
        Placed::Running { holding, free } => PlacePermitOutput {
            outcome: PlaceOutcome::Running,
            permit: None,
            holding: pick(&holding),
            free: Some(DateTime::from_secs(free)),
            now: DateTime::from_secs(now),
        },
    };
    // 置かなかった時も commit する（初めて受けた線の値の組の覚えと、控えた知らせを残すため）。
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    Ok(output)
}

pub async fn list_permits(
    db: Arc<Db>,
    _input: ListPermitsInput,
) -> Result<ListPermitsOutput, ListPermitsError> {
    const OP: &str = "ListPermits";
    let mut conn = db.read().acquire().await.map_err(|e| Failure::db(OP, e))?;
    let now_ms = db::now_millis();
    let lines = lines::stored(&mut *conn, OP).await?;
    let held = holding(&mut conn, now_ms, lines.as_ref(), OP).await?;
    Ok(ListPermitsOutput {
        permits: held.iter().map(Stored::model).collect(),
        now: DateTime::from_secs(now_ms / 1000),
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
    mode::ensure_service(&mut tx, OP).await?;
    let now_ms = db::now_millis();
    let now = now_ms / 1000;
    // 消せるのは、空けていない割り当て（いつまでが今より後か、流れている回が在って空けていない物）だけ。
    // end は始まった割り当て（始まりが今以前）だけ、cancel はまだ始まっていない割り当てだけ。
    let lines = lines::stored(&mut *tx, OP).await?;
    let held = holding(&mut tx, now_ms, lines.as_ref(), OP).await?;
    let started = how == "end";
    let hit = held
        .iter()
        .find(|stored| stored.key == key && stored.from == from && (stored.from <= now) == started);
    let removed = match hit {
        None => None,
        Some(stored) => {
            sqlx::query(
                "update permits set removed_at = ?, removed_how = ?, removed_by = ?
                 where id = ? and removed_at is null",
            )
            .bind(db::now())
            .bind(how)
            .bind(&by)
            .bind(stored.id)
            .execute(&mut *tx)
            .await
            .map_err(|e| Failure::db(OP, e))?;
            Some(stored.clone())
        }
    };
    let others = if removed.is_some() {
        Vec::new()
    } else {
        held.iter()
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
