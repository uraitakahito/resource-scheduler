//! 頼みの列: 割り当てを頼む・聞き直す・取り下げる・読む、範囲を置く、自動を止める・戻す。
//!
//! 自動で割り当ててよいかの門（[`resource_scheduler_core::queue::gate`]）・重なりの判じ
//! （[`resource_scheduler_core::permit::place`]）・書き込みは、1 つの transaction でする。
//! 計測の値は、書く接続を取る前に読む（計測の遅れで、ほかの書く操作を待たせない）。
use std::sync::Arc;
use std::time::SystemTime;

use aws_smithy_types::DateTime;
use resource_scheduler_core::permit::{self, Kind, Placed, Slot, place};
use resource_scheduler_core::queue::{Env, Hold, Outside, Scope, Wanted, gate, granted_counts};
use resource_scheduler_sdk::error::{
    AskPermitError, GetScopeError, ListAsksError, PutScopeError, SetAutoError, WithdrawAskError,
};
use resource_scheduler_sdk::input::{
    AskPermitInput, GetScopeInput, ListAsksInput, PutScopeInput, SetAutoInput, WithdrawAskInput,
};
use resource_scheduler_sdk::model::{self, AskOutcome, AskState, HoldReason, OutsideReason};
use resource_scheduler_sdk::output::{
    AskPermitOutput, GetScopeOutput, ListAsksOutput, PutScopeOutput, SetAutoOutput,
    WithdrawAskOutput,
};
use serde_json::{Value, json};
use sqlx::{Row, Sqlite, SqliteConnection};

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::metrics::Metrics;
use crate::patrol::Patrol;
use crate::permits::{self, kind_core, kind_model, one_line};
use crate::{lines, mode, notices, runs, state};

/// settings の名: 範囲と、自動を効かせているか。
const SCOPE: &str = "scope";
const AUTO: &str = "auto";
/// 「何を」の長さの上限。
const WHAT_MAX: usize = 1000;
/// resource-scheduler が自分で閉じた・取り消した時に、記録に残す名。
const SELF: &str = "resource-scheduler";

/// DB の頼みの 1 行。
#[derive(Clone, Debug)]
struct Stored {
    seq: i64,
    id: String,
    key: String,
    project: String,
    what: String,
    minutes: i64,
    light: bool,
    kinds: Vec<Kind>,
    runs: Option<i64>,
    per30: Option<i64>,
    state: String,
    keeper: bool,
    hold: Option<String>,
    outside: String,
    load1: Option<f64>,
    judged_ms: Option<i64>,
    permit_id: Option<i64>,
    auto: bool,
    asked_ms: i64,
    seen_ms: i64,
}

/// 読む欄の並び（SQL の字に埋める。SQL は字の定数だけで組む）。
macro_rules! columns {
    () => {
        "seq, id, key, project, what, minutes, light, kinds, runs, per30, state, keeper, hold, outside,
         load1, judged_ms, permit_id, auto, asked_ms, seen_ms"
    };
}

impl Stored {
    fn read(row: &sqlx::sqlite::SqliteRow) -> Result<Stored, sqlx::Error> {
        let kinds: String = row.try_get("kinds")?;
        Ok(Stored {
            seq: row.try_get("seq")?,
            id: row.try_get("id")?,
            key: row.try_get("key")?,
            project: row.try_get("project")?,
            what: row.try_get("what")?,
            minutes: row.try_get("minutes")?,
            light: row.try_get("light")?,
            kinds: kinds.split(',').filter_map(Kind::parse).collect(),
            runs: row.try_get("runs")?,
            per30: row.try_get("per30")?,
            state: row.try_get("state")?,
            keeper: row.try_get("keeper")?,
            hold: row.try_get("hold")?,
            outside: row.try_get("outside")?,
            load1: row.try_get("load1")?,
            judged_ms: row.try_get("judged_ms")?,
            permit_id: row.try_get("permit_id")?,
            auto: row.try_get("auto")?,
            asked_ms: row.try_get("asked_ms")?,
            seen_ms: row.try_get("seen_ms")?,
        })
    }

    fn wanted(&self) -> Wanted {
        Wanted {
            light: self.light,
            kinds: self.kinds.clone(),
            minutes: self.minutes,
            runs: self.runs,
            per30: self.per30,
        }
    }

    fn model(&self) -> model::Ask {
        let count = |value: Option<i64>| value.and_then(|v| i32::try_from(v).ok());
        model::Ask {
            id: self.id.clone(),
            key: self.key.clone(),
            project: self.project.clone(),
            what: self.what.clone(),
            minutes: i32::try_from(self.minutes).unwrap_or(i32::MAX),
            light: self.light,
            kinds: self.kinds.iter().map(|kind| kind_model(*kind)).collect(),
            runs: count(self.runs),
            per30: count(self.per30),
            state: match self.state.as_str() {
                "placed" => AskState::Placed,
                "withdrawn" => AskState::Withdrawn,
                "expired" => AskState::Expired,
                _ => AskState::Waiting,
            },
            keeper: self.keeper,
            hold: self.hold.as_deref().and_then(hold_model),
            outside: self.outside.split(',').filter_map(outside_model).collect(),
            load1: self.load1,
            judged_at: self.judged_ms.map(DateTime::from_millis),
            asked_at: DateTime::from_millis(self.asked_ms),
            seen_at: DateTime::from_millis(self.seen_ms),
            permit_id: self.permit_id,
            auto: self.auto,
        }
    }
}

/// 自動で割り当てなかった訳の、DB と API の字。
fn hold_key(hold: &Hold) -> &'static str {
    match hold {
        Hold::Outside(_) => "outside",
        Hold::AutoOff => "autoOff",
        Hold::PatrolStale => "patrolStale",
        Hold::NotHead { .. } => "notHead",
        Hold::Metrics => "metrics",
        Hold::Load => "load",
    }
}

fn hold_model(key: &str) -> Option<HoldReason> {
    Some(match key {
        "outside" => HoldReason::Outside,
        "autoOff" => HoldReason::AutoOff,
        "patrolStale" => HoldReason::PatrolStale,
        "notHead" => HoldReason::NotHead,
        "metrics" => HoldReason::Metrics,
        "load" => HoldReason::Load,
        "busy" => HoldReason::Busy,
        "pairLoad" => HoldReason::PairLoad,
        _ => return None,
    })
}

fn outside_key(why: Outside) -> &'static str {
    match why {
        Outside::NotLight => "notLight",
        Outside::Kind => "kind",
        Outside::Minutes => "minutes",
        Outside::Runs => "runs",
        Outside::Per30 => "per30",
    }
}

fn outside_model(key: &str) -> Option<OutsideReason> {
    Some(match key {
        "notLight" => OutsideReason::NotLight,
        "kind" => OutsideReason::Kind,
        "minutes" => OutsideReason::Minutes,
        "runs" => OutsideReason::Runs,
        "per30" => OutsideReason::Per30,
        _ => return None,
    })
}

fn scope_json(scope: &Scope) -> String {
    json!({
        "kinds": scope.kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>(),
        "maxMinutes": scope.max_minutes,
        "maxRuns": scope.max_runs,
        "maxPer30": scope.max_per30,
        "loadBelow": scope.load_below,
        "pollSeconds": scope.poll_seconds,
        "keeperWaitMinutes": scope.keeper_wait_minutes,
    })
    .to_string()
}

fn scope_from_json(text: &str) -> Option<Scope> {
    let value: Value = serde_json::from_str(text).ok()?;
    let read = |name: &str| u32::try_from(value.get(name)?.as_u64()?).ok();
    let kinds = value
        .get("kinds")?
        .as_array()?
        .iter()
        .map(|kind| kind.as_str().and_then(Kind::parse))
        .collect::<Option<Vec<_>>>()?;
    Some(Scope {
        kinds,
        max_minutes: read("maxMinutes")?,
        max_runs: read("maxRuns")?,
        max_per30: read("maxPer30")?,
        load_below: read("loadBelow")?,
        poll_seconds: read("pollSeconds")?,
        keeper_wait_minutes: read("keeperWaitMinutes")?,
    })
}

pub(crate) fn scope_model(scope: &Scope) -> model::Scope {
    let number = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
    model::Scope {
        kinds: scope.kinds.iter().map(|kind| kind_model(*kind)).collect(),
        max_minutes: number(scope.max_minutes),
        max_runs: number(scope.max_runs),
        max_per30: number(scope.max_per30),
        load_below: number(scope.load_below),
        poll_seconds: number(scope.poll_seconds),
        keeper_wait_minutes: number(scope.keeper_wait_minutes),
    }
}

fn scope_core(scope: &model::Scope) -> Result<Scope, Failure> {
    let number = |name: &str, value: i32| {
        u32::try_from(value).map_err(|_| Failure::invalid(format!("{name} は 1 以上")))
    };
    let mut kinds: Vec<Kind> = scope.kinds.iter().map(kind_core).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let scope = Scope {
        kinds,
        max_minutes: number("maxMinutes", scope.max_minutes)?,
        max_runs: number("maxRuns", scope.max_runs)?,
        max_per30: number("maxPer30", scope.max_per30)?,
        load_below: number("loadBelow", scope.load_below)?,
        poll_seconds: number("pollSeconds", scope.poll_seconds)?,
        keeper_wait_minutes: number("keeperWaitMinutes", scope.keeper_wait_minutes)?,
    };
    scope.check().map_err(Failure::invalid)?;
    Ok(scope)
}

async fn setting<'e, E>(executor: E, name: &str, operation: &str) -> Result<Option<String>, Failure>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("select value from settings where name = ?")
        .bind(name)
        .fetch_optional(executor)
        .await
        .map_err(|e| Failure::db(operation, e))
}

async fn store_setting(
    conn: &mut SqliteConnection,
    name: &str,
    value: &str,
    by: &str,
    operation: &str,
) -> Result<(), Failure> {
    sqlx::query(
        "insert into settings (name, value, updated_at, updated_by) values (?, ?, ?, ?)
         on conflict (name) do update set value = excluded.value,
           updated_at = excluded.updated_at, updated_by = excluded.updated_by",
    )
    .bind(name)
    .bind(value)
    .bind(db::now())
    .bind(by)
    .execute(conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    Ok(())
}

/// 置いてある範囲。まだ置いていなければ、初めの値。置いた字が読めなければ、中の失敗（黙って初めの値に戻さない）。
pub(crate) async fn scope_stored<'e, E>(executor: E, operation: &str) -> Result<Scope, Failure>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    match setting(executor, SCOPE, operation).await? {
        None => Ok(Scope::initial()),
        Some(text) => scope_from_json(&text)
            .ok_or_else(|| Failure::internal(operation, &"置いた範囲を読めない")),
    }
}

/// 自動を効かせているか。初めは止めたまま。
async fn auto_stored<'e, E>(executor: E, operation: &str) -> Result<bool, Failure>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    Ok(setting(executor, AUTO, operation).await?.as_deref() == Some("on"))
}

/// 頼みを API の形で読む（知らせに添える）。
pub(crate) async fn model_of(
    conn: &mut SqliteConnection,
    id: &str,
    operation: &str,
) -> Result<Option<model::Ask>, Failure> {
    Ok(find(conn, id, operation).await?.as_ref().map(Stored::model))
}

async fn find<'e, E>(executor: E, id: &str, operation: &str) -> Result<Option<Stored>, Failure>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let row = sqlx::query(concat!("select ", columns!(), " from asks where id = ?"))
        .bind(id)
        .fetch_optional(executor)
        .await
        .map_err(|e| Failure::db(operation, e))?;
    row.as_ref()
        .map(Stored::read)
        .transpose()
        .map_err(|e| Failure::db(operation, e))
}

/// 列を片付ける（書く操作の頭で呼ぶ）:
///
/// - 聞きに来なくなった待っている頼みを外す（受け持ちの判じを待つ頼みは、長く残す）。
/// - 自動で置いたのに、受け取りの印も回の始まりも無いままの割り当てを取り消す（答えが届かなかった頼み）。
pub(crate) async fn sweep(
    conn: &mut SqliteConnection,
    now_ms: i64,
    operation: &str,
) -> Result<(), Failure> {
    let scope = scope_stored(&mut *conn, operation).await?;
    sweep_with(conn, now_ms, &scope, operation).await
}

async fn sweep_with(
    conn: &mut SqliteConnection,
    now_ms: i64,
    scope: &Scope,
    operation: &str,
) -> Result<(), Failure> {
    // 受け持ちの判じを待ったまま長さで外す頼みは、黙って消さずに知らせる（頼み直せるように）。
    let lapsed = sqlx::query(
        "select id, key from asks where state = 'waiting' and keeper = 1 and seen_ms + ? <= ?
         order by seq",
    )
    .bind(scope.waits_until_ms(true, 0))
    .bind(now_ms)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    for row in &lapsed {
        let id: String = row.try_get("id").map_err(|e| Failure::db(operation, e))?;
        let key: String = row.try_get("key").map_err(|e| Failure::db(operation, e))?;
        notices::ask_expired(&mut *conn, now_ms, &key, &id, operation).await?;
    }
    sqlx::query(
        "update asks set state = 'expired', closed_ms = ?, closed_by = ?
         where state = 'waiting' and seen_ms + (case when keeper = 1 then ? else ? end) <= ?",
    )
    .bind(now_ms)
    .bind(SELF)
    .bind(scope.waits_until_ms(true, 0))
    .bind(scope.waits_until_ms(false, 0))
    .bind(now_ms)
    .execute(&mut *conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    let unseen = sqlx::query(
        "select seq, permit_id from asks
         where state = 'placed' and auto = 1 and acked_ms is null and placed_ms + ? <= ?
           and not exists (select 1 from runs where runs.permit_id = asks.permit_id)",
    )
    .bind(scope.waits_until_ms(false, 0))
    .bind(now_ms)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    for row in &unseen {
        let seq: i64 = row.try_get("seq").map_err(|e| Failure::db(operation, e))?;
        let permit: i64 = row
            .try_get("permit_id")
            .map_err(|e| Failure::db(operation, e))?;
        sqlx::query(
            "update permits set removed_at = ?, removed_how = 'cancel', removed_by = ?
             where id = ? and removed_at is null",
        )
        .bind(db::now())
        .bind(SELF)
        .bind(permit)
        .execute(&mut *conn)
        .await
        .map_err(|e| Failure::db(operation, e))?;
        sqlx::query(
            "update asks set state = 'expired', closed_ms = ?, closed_by = ? where seq = ?",
        )
        .bind(now_ms)
        .bind(SELF)
        .bind(seq)
        .execute(&mut *conn)
        .await
        .map_err(|e| Failure::db(operation, e))?;
        tracing::info!(
            permit,
            "受け取りの印が無いので、自動で置いた割り当てを取り消した"
        );
    }
    Ok(())
}

/// 環境の受け持ちが、割り当てを置く頼みを名指した（`PlacePermit` の `askId`）: 待っているその頼みを、今見た事にする
/// （続く片付けが、長さで外さない）。この Key の待っている頼みに無ければ断る（もう置いた・取り下げた・列から外した
/// 頼みに割り当てを置くと、頼んだ側には「頼み直す」の知らせと割り当ての両方が届く）。
pub(crate) async fn seen_by_keeper(
    conn: &mut SqliteConnection,
    ask_id: &str,
    key: &str,
    now_ms: i64,
    operation: &str,
) -> Result<(), Failure> {
    let seen =
        sqlx::query("update asks set seen_ms = ? where id = ? and key = ? and state = 'waiting'")
            .bind(now_ms)
            .bind(ask_id)
            .bind(key)
            .execute(conn)
            .await
            .map_err(|e| Failure::db(operation, e))?;
    if seen.rows_affected() == 0 {
        return Err(Failure::invalid(
            "askId の頼みが、この Key の待っている頼みに無い（置いた・取り下げた・列から外した頼みには置けない。\
             askId を外して置くか、頼んだ側の頼み直しを待つ）",
        ));
    }
    Ok(())
}

/// 環境の受け持ちが割り当てを置いた時に、待っているその頼みを「置いた」にして列から外す。
pub(crate) async fn placed_by_keeper(
    conn: &mut SqliteConnection,
    ask_id: &str,
    key: &str,
    permit: i64,
    now_ms: i64,
    operation: &str,
) -> Result<(), Failure> {
    sqlx::query(
        "update asks set state = 'placed', permit_id = ?, placed_ms = ?, acked_ms = ?, auto = 0,
           keeper = 0, hold = null, outside = ''
         where id = ? and key = ? and state = 'waiting'",
    )
    .bind(permit)
    .bind(now_ms)
    .bind(now_ms)
    .bind(ask_id)
    .bind(key)
    .execute(conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    Ok(())
}

/// 頼みの id の形（回の id と同じ）。
pub(crate) fn ask_id(text: &str) -> Result<String, Failure> {
    runs::run_id(text)
}

pub async fn ask_permit(
    db: Arc<Db>,
    metrics: Arc<Metrics>,
    patrol: Arc<Patrol>,
    input: AskPermitInput,
) -> Result<AskPermitOutput, AskPermitError> {
    const OP: &str = "AskPermit";
    let id = ask_id(&input.id)?;
    let lines = lines::from_model(&input.lines)?;
    let by = one_line("by", &input.by)?;
    let key = one_line("key", &input.key)?;
    let project = one_line("project", &input.project)?;
    let what = input.what.trim().to_owned();
    if what.is_empty() || what.contains(['\n', '\r']) || what.chars().count() > WHAT_MAX {
        return Err(Failure::invalid(format!(
            "what は、改行を含まない 1 字から {WHAT_MAX} 字の 1 行にする"
        ))
        .into());
    }
    let minutes = i64::from(input.minutes);
    if !(1..=i64::from(lines.max_minutes)).contains(&minutes) {
        return Err(Failure::invalid(format!(
            "minutes は 1 から {}（maxMinutes）まで",
            lines.max_minutes
        ))
        .into());
    }
    let count = |name: &str, value: Option<i32>| match value {
        Some(value) if !(1..=i64::from(lines.max_runs)).contains(&i64::from(value)) => {
            Err(Failure::invalid(format!(
                "{name} は 1 から {}（maxRuns）まで",
                lines.max_runs
            )))
        }
        other => Ok(other.map(i64::from)),
    };
    let wanted_runs = count("runs", input.runs)?;
    let wanted_per30 = count("per30", input.per30)?;
    let mut kinds: Vec<Kind> = input.kinds.iter().flatten().map(kind_core).collect();
    kinds.sort_unstable();
    kinds.dedup();
    // 割り当てを置く時と同じ形の確かめを、列に入れる前に通す（頭に来てから断らない）。
    permit::check(
        &permit::Ask {
            key: key.clone(),
            what: what.clone(),
            minutes,
            start: None,
            light: input.light.unwrap_or(false),
            // 名指しは環境の受け持ちが置く時に決める物で、頼みには無い。
            pair: false,
            raw: false,
            holds_pushes: false,
            kinds: kinds.clone(),
            runs: wanted_runs,
            per30: wanted_per30,
            load1: None,
        },
        &lines,
    )
    .map_err(|refused| Failure::invalid(refused.0))?;

    // 計測は、書く接続を取る前に読む。自動を止めている間は読まない（門が先に止める）。
    let (usable, load1) = if auto_stored(db.read(), OP).await? {
        let state = state::output(SystemTime::now(), metrics.read().await);
        (state.usable, state.load1)
    } else {
        (false, None)
    };

    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    // 今は、書く接続を取った後に読む（待っている間に進んだ時刻で判じない）。
    let now_ms = db::now_millis();
    let now = now_ms / 1000;
    let scope = scope_stored(&mut *tx, OP).await?;
    sweep_with(&mut tx, now_ms, &scope, OP).await?;

    // 同じ id の聞き直し。置いた後・閉じた後は、線の値の組に依らず、前の結果を返す。
    let existing = find(&mut *tx, &id, OP).await?;
    if let Some(stored) = &existing {
        if stored.key != key {
            return Err(
                Failure::invalid("この id は、別の Key の頼みが使っている".to_owned()).into(),
            );
        }
        if stored.state != "waiting" {
            let mut stored = stored.clone();
            let mut permit = None;
            if stored.state == "placed" {
                // 置いた後の聞き直しは、受け取りの印。
                sqlx::query(
                    "update asks set seen_ms = ?, acked_ms = coalesce(acked_ms, ?) where seq = ?",
                )
                .bind(now_ms)
                .bind(now_ms)
                .bind(stored.seq)
                .execute(&mut *tx)
                .await
                .map_err(|e| Failure::db(OP, e))?;
                stored.seen_ms = now_ms;
                if let Some(permit_id) = stored.permit_id {
                    permit = permits::model_of(&mut tx, permit_id, OP).await?;
                }
            }
            tx.commit().await.map_err(|e| Failure::db(OP, e))?;
            return Ok(AskPermitOutput {
                outcome: if permit.is_some() {
                    AskOutcome::Placed
                } else {
                    AskOutcome::Closed
                },
                ask: stored.model(),
                permit,
                ahead: None,
                holding: Vec::new(),
                free: None,
                now: DateTime::from_secs(now),
            });
        }
    }

    lines::agree(&mut tx, &lines, &by, OP).await?;
    // 回の長さの上限を越えた回は、先に知らせを控える（その回の割り当ては、もう空いている物として読む）。
    notices::sweep(&mut tx, now_ms, &lines, OP).await?;

    let mut stored = match existing {
        Some(mut stored) => {
            sqlx::query("update asks set seen_ms = ? where seq = ?")
                .bind(now_ms)
                .bind(stored.seq)
                .execute(&mut *tx)
                .await
                .map_err(|e| Failure::db(OP, e))?;
            stored.seen_ms = now_ms;
            stored
        }
        None => {
            let light = input.light.unwrap_or(false);
            let kinds_text = kinds
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let seq: i64 = sqlx::query_scalar(
                "insert into asks (id, key, project, what, minutes, light, kinds, runs, per30, state,
                   asked_ms, seen_ms, created_at, created_by)
                 values (?, ?, ?, ?, ?, ?, ?, ?, ?, 'waiting', ?, ?, ?, ?) returning seq",
            )
            .bind(&id)
            .bind(&key)
            .bind(&project)
            .bind(&what)
            .bind(minutes)
            .bind(light)
            .bind(&kinds_text)
            .bind(wanted_runs)
            .bind(wanted_per30)
            .bind(now_ms)
            .bind(now_ms)
            .bind(db::now())
            .bind(&by)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| Failure::db(OP, e))?;
            Stored {
                seq,
                id,
                key,
                project,
                what,
                minutes,
                light,
                kinds,
                runs: wanted_runs,
                per30: wanted_per30,
                state: "waiting".to_owned(),
                keeper: false,
                hold: None,
                outside: String::new(),
                load1: None,
                judged_ms: None,
                permit_id: None,
                auto: false,
                asked_ms: now_ms,
                seen_ms: now_ms,
            }
        }
    };

    // 受け持ちの判じを待つ頼みは、前に居ても数えない（待っているのは CPU でなく判じ。列を止めない）。
    let ahead: i64 = sqlx::query_scalar(
        "select count(*) from asks where state = 'waiting' and keeper = 0 and seq < ?",
    )
    .bind(stored.seq)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    let wanted = stored.wanted();
    let env = Env {
        auto: auto_stored(&mut *tx, OP).await?,
        patrol: patrol.fresh(now_ms),
        usable,
        load1,
    };
    stored.load1 = load1;
    stored.judged_ms = Some(now_ms);

    let mut holding = Vec::new();
    let mut free = None;
    let mut permit = None;
    let gated = gate(
        &scope,
        &wanted,
        usize::try_from(ahead).unwrap_or(usize::MAX),
        &env,
    );
    match gated {
        Some(hold) => {
            stored.keeper = hold.needs_keeper();
            stored.hold = Some(hold_key(&hold).to_owned());
            stored.outside = match &hold {
                Hold::Outside(whys) => whys
                    .iter()
                    .map(|why| outside_key(*why))
                    .collect::<Vec<_>>()
                    .join(","),
                _ => String::new(),
            };
        }
        None => {
            // 範囲の上限が線の値より大きく置かれていても、置く回数は線の値までにする。
            let (runs, per30) = granted_counts(&scope, &wanted);
            let runs = runs.min(i64::from(lines.max_runs));
            let per30 = per30.min(runs);
            let ask = permit::Ask {
                key: stored.key.clone(),
                what: stored.what.clone(),
                minutes: stored.minutes,
                start: None,
                light: true,
                pair: false,
                raw: false,
                holds_pushes: false,
                kinds: stored.kinds.clone(),
                runs: Some(runs),
                per30: Some(per30),
                load1,
            };
            let held = permits::holding(&mut tx, now_ms, Some(&lines), OP).await?;
            let slots: Vec<Slot> = held.iter().map(permits::Stored::slot).collect();
            let pick = |ids: &[i64]| -> Vec<model::Permit> {
                held.iter()
                    .filter(|permit| ids.contains(&permit.id))
                    .map(permits::Stored::model)
                    .collect()
            };
            stored.keeper = false;
            stored.outside = String::new();
            match place(now, &slots, &ask, &lines).map_err(|refused| Failure::invalid(refused.0))? {
                Placed::Yes { from, until } => {
                    let placed = permits::insert(
                        &mut tx,
                        &ask,
                        &stored.project,
                        from,
                        until,
                        &format!("auto（{by}）"),
                        OP,
                    )
                    .await?;
                    stored.state = "placed".to_owned();
                    stored.hold = None;
                    stored.permit_id = Some(placed.id);
                    stored.auto = true;
                    tracing::info!(
                        id = placed.id,
                        key = stored.key,
                        from,
                        until,
                        ask = stored.id,
                        "頼みに、自動で割り当てを置いた"
                    );
                    permit = Some(placed.model());
                }
                Placed::Busy {
                    holding: ids,
                    free: at,
                } => {
                    stored.hold = Some("busy".to_owned());
                    holding = pick(&ids);
                    free = Some(DateTime::from_secs(at));
                }
                Placed::Load { holding: ids, .. } => {
                    stored.hold = Some("pairLoad".to_owned());
                    holding = pick(&ids);
                }
                // 相手の名指しの割り当てで軽い形の外の回が流れている: 順番待ちと同じ（空く時刻はその回の上限の終わり）。
                Placed::Running {
                    holding: ids,
                    free: at,
                } => {
                    stored.hold = Some("busy".to_owned());
                    holding = pick(&ids);
                    free = Some(DateTime::from_secs(at));
                }
            }
        }
    }
    sqlx::query(
        "update asks set state = ?, keeper = ?, hold = ?, outside = ?, load1 = ?, judged_ms = ?,
           permit_id = ?, auto = ?, placed_ms = ?
         where seq = ?",
    )
    .bind(&stored.state)
    .bind(stored.keeper)
    .bind(&stored.hold)
    .bind(&stored.outside)
    .bind(stored.load1)
    .bind(stored.judged_ms)
    .bind(stored.permit_id)
    .bind(stored.auto)
    .bind(permit.as_ref().map(|_| now_ms))
    .bind(stored.seq)
    .execute(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    Ok(AskPermitOutput {
        outcome: if permit.is_some() {
            AskOutcome::Placed
        } else if stored.keeper {
            AskOutcome::Keeper
        } else {
            AskOutcome::Waiting
        },
        ask: stored.model(),
        permit,
        ahead: i32::try_from(ahead).ok(),
        holding,
        free,
        now: DateTime::from_secs(now),
    })
}

pub async fn withdraw_ask(
    db: Arc<Db>,
    input: WithdrawAskInput,
) -> Result<WithdrawAskOutput, WithdrawAskError> {
    const OP: &str = "WithdrawAsk";
    let id = ask_id(&input.id)?;
    let by = one_line("by", &input.by)?;
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    let now_ms = db::now_millis();
    sweep(&mut tx, now_ms, OP).await?;
    let done = sqlx::query(
        "update asks set state = 'withdrawn', closed_ms = ?, closed_by = ?
         where id = ? and state = 'waiting'",
    )
    .bind(now_ms)
    .bind(&by)
    .bind(&id)
    .execute(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    let stored = find(&mut *tx, &id, OP).await?;
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    Ok(WithdrawAskOutput {
        withdrawn: done.rows_affected() > 0,
        ask: stored.as_ref().map(Stored::model),
    })
}

pub async fn list_asks(
    db: Arc<Db>,
    _input: ListAsksInput,
) -> Result<ListAsksOutput, ListAsksError> {
    const OP: &str = "ListAsks";
    let mut conn = db.read().acquire().await.map_err(|e| Failure::db(OP, e))?;
    let now_ms = db::now_millis();
    let scope = scope_stored(&mut *conn, OP).await?;
    let rows = sqlx::query(concat!(
        "select ",
        columns!(),
        " from asks where state = 'waiting' order by seq"
    ))
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    let asks: Vec<Stored> = rows
        .iter()
        .map(Stored::read)
        .collect::<Result<_, _>>()
        .map_err(|e| Failure::db(OP, e))?;
    Ok(ListAsksOutput {
        // 聞きに来なくなった頼みは、次の書く操作が外す。それまでも、列には出さない。
        asks: asks
            .iter()
            .filter(|ask| scope.waits_until_ms(ask.keeper, ask.seen_ms) > now_ms)
            .map(Stored::model)
            .collect(),
        now: DateTime::from_secs(now_ms / 1000),
    })
}

pub async fn get_scope(
    db: Arc<Db>,
    _input: GetScopeInput,
) -> Result<GetScopeOutput, GetScopeError> {
    const OP: &str = "GetScope";
    let mut conn = db.read().acquire().await.map_err(|e| Failure::db(OP, e))?;
    let scope = scope_stored(&mut *conn, OP).await?;
    Ok(GetScopeOutput {
        scope: scope_model(&scope),
        auto: auto_stored(&mut *conn, OP).await?,
    })
}

pub async fn put_scope(db: Arc<Db>, input: PutScopeInput) -> Result<PutScopeOutput, PutScopeError> {
    const OP: &str = "PutScope";
    let scope = scope_core(&input.scope)?;
    let by = one_line("by", &input.by)?;
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    store_setting(&mut tx, SCOPE, &scope_json(&scope), &by, OP).await?;
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    tracing::info!(by, "範囲を置いた");
    Ok(PutScopeOutput {
        scope: scope_model(&scope),
    })
}

pub async fn set_auto(db: Arc<Db>, input: SetAutoInput) -> Result<SetAutoOutput, SetAutoError> {
    const OP: &str = "SetAuto";
    let by = one_line("by", &input.by)?;
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    let value = if input.on { "on" } else { "off" };
    store_setting(&mut tx, AUTO, value, &by, OP).await?;
    if input.on {
        // 止めていた間に、止めている事だけを訳に受け持ちへ回した頼みは、列から外す（頼んだ側は、今までの道で
        // 受け持ちに送っていて、聞きに来ない。残すと、戻した後の頼みが列の頭になれない）。
        sqlx::query(
            "update asks set state = 'expired', closed_ms = ?, closed_by = ?
             where state = 'waiting' and hold = 'autoOff'",
        )
        .bind(db::now_millis())
        .bind(SELF)
        .execute(&mut *tx)
        .await
        .map_err(|e| Failure::db(OP, e))?;
    }
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    tracing::info!(by, on = input.on, "自動を替えた");
    Ok(SetAutoOutput { auto: input.on })
}
