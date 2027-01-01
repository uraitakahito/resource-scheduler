//! 手の道の頼みと答えの記録・過ぎた記録を読む・自動の判じを流し直す。
//!
//! - 入れる（[`import_hand_asks`]）: host の file の仕組みが残した頼みと答えを、判じないで入れる。割り当てと回の表には
//!   触れないので、「手の道の間」でなくても受ける。同じ記録を 2 度入れても、行は増えない（頼みは id、答えは Key・時刻・形）。
//! - 読む（[`list_history`]）: 消した割り当て・終わった回も含めて、時刻の間で読む（host の file の記録と突き合わせる）。
//! - 流し直す（[`replay_hand_asks`]）: 入れてある頼みに、自動の判じ（範囲の門と、割り当ての重なり）を当てて、
//!   自動なら何と答えたかを出す。何も書かない。記録から決まらない物（自動が効いていたか・見回り・列の前）は、
//!   効いている・新しい・誰も居ないと置く。重なる割り当ては、host で置いた時刻（手の道の答えの時刻）で選ぶ。
use std::collections::HashMap;
use std::sync::Arc;

use aws_smithy_types::DateTime;
use aws_smithy_types::date_time::Format;
use resource_scheduler_core::lines::Lines;
use resource_scheduler_core::permit::{self, Kind, Placed, Slot, place};
use resource_scheduler_core::queue::{Env, Hold, Outside, Wanted, gate, granted_counts};
use resource_scheduler_sdk::error::{ImportHandAsksError, ListHistoryError, ReplayHandAsksError};
use resource_scheduler_sdk::input::{ImportHandAsksInput, ListHistoryInput, ReplayHandAsksInput};
use resource_scheduler_sdk::model::{
    AskOutcome, HandAnswer, HandAnswerHow, HandAsk, HandReplay, HoldReason, OutsideReason,
    PermitRecord, RemoveHow, RunEndedHow, RunMode, RunRecord,
};
use resource_scheduler_sdk::output::{
    ImportHandAsksOutput, ListHistoryOutput, ReplayHandAsksOutput,
};
use sqlx::{Row, SqliteConnection};

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::permits::{WHAT_MAX, kind_core, kind_model, one_line};
use crate::runs::{amount, run_id};
use crate::{lines, queue};

/// 1 度に入れられる頼み・答えの数の上限（それぞれ）。
const RECORDS_MAX: usize = 2000;

/// 1 度に読む・流し直す間の長さの上限（ミリ秒。24 時間）。
const WINDOW_MAX_MS: i64 = 24 * 60 * 60 * 1000;

/// 入れる頼み（確かめた後の形）。
struct NewAsk {
    id: String,
    at_ms: i64,
    key: String,
    project: String,
    what: String,
    minutes: i64,
    load1: Option<f64>,
}

/// 入れる答え（確かめた後の形）。
struct NewAnswer {
    at_ms: i64,
    key: String,
    project: String,
    how: &'static str,
    ask: Option<String>,
    what: String,
    load1: Option<f64>,
    minutes: Option<i64>,
    permit: Option<(i64, i64)>,
    light: bool,
    raw: bool,
    holds_pushes: bool,
    kinds: String,
    runs: Option<i64>,
    per30: Option<i64>,
    retry: Option<i64>,
    holding: Option<i64>,
}

/// 誤りに、どの記録かを添える。
fn at(place: String, failure: Failure) -> Failure {
    match failure {
        Failure::Invalid(message) => Failure::invalid(format!("{place}: {message}")),
        other => other,
    }
}

/// 時刻をミリ秒にする。
fn millis(name: &str, at: &DateTime) -> Result<i64, Failure> {
    at.to_millis()
        .ok()
        .filter(|ms| *ms >= 0)
        .ok_or_else(|| Failure::invalid(format!("{name} が時刻として読めない")))
}

/// 改行を含まない、1 字から [`WHAT_MAX`] 字の 1 行。
fn what_line(text: &str) -> Result<String, Failure> {
    let text = text.trim();
    if text.is_empty() || text.contains(['\n', '\r']) || text.chars().count() > WHAT_MAX {
        return Err(Failure::invalid(format!(
            "what は、改行を含まない 1 字から {WHAT_MAX} 字の 1 行にする"
        )));
    }
    Ok(text.to_owned())
}

/// 1 以上の数。
fn count(name: &str, value: Option<i32>) -> Result<Option<i64>, Failure> {
    match value {
        Some(v) if v < 1 => Err(Failure::invalid(format!("{name} は 1 以上"))),
        other => Ok(other.map(i64::from)),
    }
}

fn load(value: Option<f64>) -> Result<Option<f64>, Failure> {
    value.map(|v| amount("load1", v)).transpose()
}

fn how_key(how: &HandAnswerHow) -> &'static str {
    match how {
        HandAnswerHow::Permit => "permit",
        HandAnswerHow::Ahead => "ahead",
        HandAnswerHow::Hold => "hold",
        HandAnswerHow::Busy => "busy",
        HandAnswerHow::Load => "load",
    }
}

fn how_model(key: &str) -> Option<HandAnswerHow> {
    Some(match key {
        "permit" => HandAnswerHow::Permit,
        "ahead" => HandAnswerHow::Ahead,
        "hold" => HandAnswerHow::Hold,
        "busy" => HandAnswerHow::Busy,
        "load" => HandAnswerHow::Load,
        _ => return None,
    })
}

fn kinds_text(kinds: Option<&Vec<resource_scheduler_sdk::model::Kind>>) -> String {
    let mut kinds: Vec<Kind> = kinds.into_iter().flatten().map(kind_core).collect();
    kinds.sort_unstable();
    kinds.dedup();
    kinds
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

fn kinds_of(text: &str) -> Vec<Kind> {
    text.split(',').filter_map(Kind::parse).collect()
}

fn read_ask(record: &HandAsk) -> Result<NewAsk, Failure> {
    let minutes = i64::from(record.minutes);
    if minutes < 1 {
        return Err(Failure::invalid("minutes は 1 以上"));
    }
    Ok(NewAsk {
        id: run_id(&record.id)?,
        at_ms: millis("at", &record.at)?,
        key: one_line("key", &record.key)?,
        project: one_line("project", &record.project)?,
        what: what_line(&record.what)?,
        minutes,
        load1: load(record.load1)?,
    })
}

fn read_answer(record: &HandAnswer) -> Result<NewAnswer, Failure> {
    let permit = match (&record.permit_from, &record.permit_until) {
        (Some(from), Some(until)) => {
            let (from, until) = (from.secs(), until.secs());
            if from < 0 || until <= from {
                return Err(Failure::invalid("permitUntil は permitFrom より後にする"));
            }
            Some((from, until))
        }
        (None, None) => None,
        _ => {
            return Err(Failure::invalid(
                "permitFrom と permitUntil は、両方書くか、どちらも書かない",
            ));
        }
    };
    let placed = matches!(record.how, HandAnswerHow::Permit | HandAnswerHow::Ahead);
    if placed != permit.is_some() {
        return Err(Failure::invalid(
            "置いた割り当て（permitFrom・permitUntil）は、how が permit・ahead の答えにだけ書く",
        ));
    }
    Ok(NewAnswer {
        at_ms: millis("at", &record.at)?,
        key: one_line("key", &record.key)?,
        project: one_line("project", &record.project)?,
        how: how_key(&record.how),
        ask: record.ask.as_deref().map(run_id).transpose()?,
        what: what_line(&record.what)?,
        load1: load(record.load1)?,
        minutes: count("minutes", record.minutes)?,
        permit,
        light: record.light.unwrap_or(false),
        raw: record.raw.unwrap_or(false),
        holds_pushes: record.holds_pushes.unwrap_or(false),
        kinds: kinds_text(record.kinds.as_ref()),
        runs: count("runs", record.runs)?,
        per30: count("per30", record.per30)?,
        retry: record.retry.as_ref().map(DateTime::secs),
        holding: record.holding.map(i64::from).filter(|n| *n >= 0),
    })
}

/// 頼みを入れる。足したら真。同じ id の行が在れば何も書かない（Key が違えば断る）。
async fn put_ask(
    tx: &mut SqliteConnection,
    ask: &NewAsk,
    by: &str,
    operation: &str,
) -> Result<bool, Failure> {
    let known: Option<String> = sqlx::query_scalar("select key from hand_asks where id = ?")
        .bind(&ask.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| Failure::db(operation, e))?;
    if let Some(key) = known {
        if key != ask.key {
            return Err(Failure::invalid(
                "この id は、別の Key の頼みが使っている".to_owned(),
            ));
        }
        return Ok(false);
    }
    sqlx::query(
        "insert into hand_asks (id, at_ms, key, project, what, minutes, load1, created_at, created_by)
         values (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&ask.id)
    .bind(ask.at_ms)
    .bind(&ask.key)
    .bind(&ask.project)
    .bind(&ask.what)
    .bind(ask.minutes)
    .bind(ask.load1)
    .bind(db::now())
    .bind(by)
    .execute(&mut *tx)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    Ok(true)
}

/// 答えを入れる。足したら真。同じ Key・時刻・形の行が在れば何も書かない。
async fn put_answer(
    tx: &mut SqliteConnection,
    answer: &NewAnswer,
    by: &str,
    operation: &str,
) -> Result<bool, Failure> {
    let done = sqlx::query(
        "insert into hand_answers (at_ms, key, project, how, ask_id, what, load1, minutes,
           permit_from, permit_until, light, raw, holds_pushes, kinds, runs, per30, retry_at, holding,
           created_at, created_by)
         values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         on conflict (key, at_ms, how) do nothing",
    )
    .bind(answer.at_ms)
    .bind(&answer.key)
    .bind(&answer.project)
    .bind(answer.how)
    .bind(&answer.ask)
    .bind(&answer.what)
    .bind(answer.load1)
    .bind(answer.minutes)
    .bind(answer.permit.map(|(from, _)| from))
    .bind(answer.permit.map(|(_, until)| until))
    .bind(answer.light)
    .bind(answer.raw)
    .bind(answer.holds_pushes)
    .bind(&answer.kinds)
    .bind(answer.runs)
    .bind(answer.per30)
    .bind(answer.retry)
    .bind(answer.holding)
    .bind(db::now())
    .bind(by)
    .execute(&mut *tx)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    Ok(done.rows_affected() > 0)
}

pub async fn import_hand_asks(
    db: Arc<Db>,
    input: ImportHandAsksInput,
) -> Result<ImportHandAsksOutput, ImportHandAsksError> {
    const OP: &str = "ImportHandAsks";
    let by = one_line("by", &input.by)?;
    let ask_records = input.asks.unwrap_or_default();
    let answer_records = input.answers.unwrap_or_default();
    if ask_records.len() > RECORDS_MAX || answer_records.len() > RECORDS_MAX {
        return Err(
            Failure::invalid(format!("asks・answers は、それぞれ {RECORDS_MAX} 個まで")).into(),
        );
    }
    let new_asks = ask_records
        .iter()
        .enumerate()
        .map(|(i, record)| {
            read_ask(record).map_err(|e| at(format!("asks[{i}]（{}）", record.id), e))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let new_answers = answer_records
        .iter()
        .enumerate()
        .map(|(i, record)| read_answer(record).map_err(|e| at(format!("answers[{i}]"), e)))
        .collect::<Result<Vec<_>, _>>()?;

    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    let mut asks_added = 0;
    for (i, ask) in new_asks.iter().enumerate() {
        let added = put_ask(&mut tx, ask, &by, OP)
            .await
            .map_err(|e| at(format!("asks[{i}]（{}）", ask.id), e))?;
        asks_added += usize::from(added);
    }
    let mut answers_added = 0;
    for answer in &new_answers {
        answers_added += usize::from(put_answer(&mut tx, answer, &by, OP).await?);
    }
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    tracing::info!(
        by,
        asks = new_asks.len(),
        asks_added,
        answers = new_answers.len(),
        answers_added,
        "手の道の頼みと答えの記録を入れた"
    );
    let number = |value: usize| i32::try_from(value).unwrap_or(i32::MAX);
    Ok(ImportHandAsksOutput {
        asks_added: number(asks_added),
        asks_known: number(new_asks.len() - asks_added),
        answers_added: number(answers_added),
        answers_known: number(new_answers.len() - answers_added),
        now: DateTime::from_millis(db::now_millis()),
    })
}

/// 読む・流し直す間（ミリ秒）。`until` は `from` より後で、長さは [`WINDOW_MAX_MS`] まで。
fn window(from: &DateTime, until: &DateTime) -> Result<(i64, i64), Failure> {
    let (from, until) = (millis("from", from)?, millis("until", until)?);
    if until <= from || until - from > WINDOW_MAX_MS {
        return Err(Failure::invalid(
            "until は from より後で、from から 24 時間までにする",
        ));
    }
    Ok((from, until))
}

/// DB の時刻の字（[`db::stamp`] の形）を読む。
fn stamp_time(text: &str) -> Option<DateTime> {
    DateTime::from_str(text, Format::DateTime).ok()
}

fn narrow(value: Option<i64>) -> Option<i32> {
    value.and_then(|v| i32::try_from(v).ok())
}

fn permit_record(row: &sqlx::sqlite::SqliteRow) -> Result<PermitRecord, sqlx::Error> {
    let kinds: String = row.try_get("kinds")?;
    let removed_at: Option<String> = row.try_get("removed_at")?;
    let removed_how: Option<String> = row.try_get("removed_how")?;
    let removed = removed_at.as_deref().and_then(stamp_time);
    Ok(PermitRecord {
        key: row.try_get("key")?,
        project: row.try_get("project")?,
        what: row.try_get("what")?,
        from: DateTime::from_secs(row.try_get("from_at")?),
        until: DateTime::from_secs(row.try_get("until_at")?),
        light: Some(row.try_get("light")?),
        raw: Some(row.try_get("raw")?),
        holds_pushes: Some(row.try_get("holds_pushes")?),
        kinds: Some(kinds_of(&kinds).into_iter().map(kind_model).collect()),
        runs: narrow(row.try_get("runs")?),
        per30: narrow(row.try_get("per30")?),
        removed_how: removed.as_ref().and(match removed_how.as_deref() {
            Some("cancel") => Some(RemoveHow::Cancel),
            Some(_) => Some(RemoveHow::End),
            None => None,
        }),
        removed,
    })
}

fn run_record(row: &sqlx::sqlite::SqliteRow) -> Result<RunRecord, sqlx::Error> {
    let mode: String = row.try_get("mode")?;
    let ended_ms: Option<i64> = row.try_get("ended_ms")?;
    let ended_how: Option<String> = row.try_get("ended_how")?;
    let permit_from: Option<i64> = row.try_get("permit_from")?;
    let beat_ms: Option<i64> = row.try_get("beat_ms")?;
    Ok(RunRecord {
        id: row.try_get("id")?,
        key: row.try_get("key")?,
        project: row.try_get("project")?,
        role: row.try_get("role")?,
        kind: row.try_get("kind")?,
        mode: match mode.as_str() {
            "permit" => RunMode::Permit,
            "raw" => RunMode::Raw,
            "push" => RunMode::Push,
            _ => RunMode::Short,
        },
        at: DateTime::from_millis(row.try_get("at_ms")?),
        permit_from: permit_from.map(DateTime::from_secs),
        light: Some(row.try_get("light")?),
        worktree: row.try_get("worktree")?,
        real_worktree: Some(row.try_get("real_worktree")?),
        repo: row.try_get("repo")?,
        dir: row.try_get("dir")?,
        shape: row.try_get("shape")?,
        print: Some(row.try_get("print")?),
        target: row.try_get("target")?,
        command: row.try_get("command")?,
        load1: Some(row.try_get("load1")?),
        pid: row.try_get("pid")?,
        pid_started: row.try_get("pid_started")?,
        idle: Some(row.try_get("idle")?),
        beat: beat_ms.map(DateTime::from_millis),
        ended: ended_ms.map(DateTime::from_millis),
        ended_how: ended_ms.and(match ended_how.as_deref() {
            Some("gone") => Some(RunEndedHow::Gone),
            Some(_) => Some(RunEndedHow::End),
            None => None,
        }),
        seconds: row.try_get("seconds")?,
        status: narrow(row.try_get("status")?),
        signal: row.try_get("signal")?,
        stopped: row.try_get("stopped")?,
        stuck: Some(row.try_get("stuck")?),
        built: row.try_get("built")?,
    })
}

pub async fn list_history(
    db: Arc<Db>,
    input: ListHistoryInput,
) -> Result<ListHistoryOutput, ListHistoryError> {
    const OP: &str = "ListHistory";
    let (from_ms, until_ms) = window(&input.from, &input.until)?;
    // 読む接続の transaction（割り当てと回を、同じ時点で読む）。
    let mut tx = db.read().begin().await.map_err(|e| Failure::db(OP, e))?;
    // 割り当ての時刻は秒。間の端は、秒に広げて重なりを見る。
    let permit_rows = sqlx::query(
        "select key, project, what, from_at, until_at, light, raw, holds_pushes, kinds, runs, per30,
           removed_at, removed_how
         from permits where from_at * 1000 < ? and until_at * 1000 > ? order by from_at, id",
    )
    .bind(until_ms)
    .bind(from_ms)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    let run_rows = sqlx::query(
        "select runs.id, runs.key, runs.project, runs.role, runs.kind, runs.mode, runs.at_ms,
           permits.from_at as permit_from, runs.light, runs.worktree, runs.real_worktree, runs.repo,
           runs.dir, runs.shape, runs.print, runs.target, runs.command, runs.load1, runs.pid,
           runs.pid_started, runs.idle, runs.beat_ms, runs.ended_ms, runs.ended_how, runs.seconds,
           runs.status, runs.signal, runs.stopped, runs.stuck, runs.built
         from runs left join permits on permits.id = runs.permit_id
         where runs.at_ms >= ? and runs.at_ms < ? order by runs.at_ms, runs.rowid",
    )
    .bind(from_ms)
    .bind(until_ms)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    let permits = permit_rows
        .iter()
        .map(permit_record)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| Failure::db(OP, e))?;
    let runs = run_rows
        .iter()
        .map(run_record)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| Failure::db(OP, e))?;
    Ok(ListHistoryOutput {
        permits,
        runs,
        now: DateTime::from_millis(db::now_millis()),
    })
}

/// 入れてある答えの 1 行。
struct StoredAnswer {
    model: HandAnswer,
    at_ms: i64,
    placed: bool,
    light: bool,
    kinds: Vec<Kind>,
    runs: Option<i64>,
    per30: Option<i64>,
}

fn stored_answer(row: &sqlx::sqlite::SqliteRow) -> Result<StoredAnswer, sqlx::Error> {
    let how: String = row.try_get("how")?;
    let kinds: String = row.try_get("kinds")?;
    let kinds = kinds_of(&kinds);
    let at_ms: i64 = row.try_get("at_ms")?;
    let light: bool = row.try_get("light")?;
    let runs: Option<i64> = row.try_get("runs")?;
    let per30: Option<i64> = row.try_get("per30")?;
    let permit_from: Option<i64> = row.try_get("permit_from")?;
    let permit_until: Option<i64> = row.try_get("permit_until")?;
    let retry: Option<i64> = row.try_get("retry_at")?;
    Ok(StoredAnswer {
        model: HandAnswer {
            at: DateTime::from_millis(at_ms),
            key: row.try_get("key")?,
            project: row.try_get("project")?,
            how: how_model(&how).unwrap_or(HandAnswerHow::Hold),
            ask: row.try_get("ask_id")?,
            what: row.try_get("what")?,
            load1: row.try_get("load1")?,
            minutes: narrow(row.try_get("minutes")?),
            permit_from: permit_from.map(DateTime::from_secs),
            permit_until: permit_until.map(DateTime::from_secs),
            light: Some(light),
            raw: Some(row.try_get("raw")?),
            holds_pushes: Some(row.try_get("holds_pushes")?),
            kinds: Some(kinds.iter().copied().map(kind_model).collect()),
            runs: narrow(runs),
            per30: narrow(per30),
            retry: retry.map(DateTime::from_secs),
            holding: narrow(row.try_get("holding")?),
        },
        at_ms,
        placed: permit_from.is_some(),
        light,
        kinds,
        runs,
        per30,
    })
}

fn hold_model(hold: &Hold) -> HoldReason {
    match hold {
        Hold::Outside(_) => HoldReason::Outside,
        Hold::AutoOff => HoldReason::AutoOff,
        Hold::PatrolStale => HoldReason::PatrolStale,
        Hold::NotHead { .. } => HoldReason::NotHead,
        Hold::Metrics => HoldReason::Metrics,
        Hold::Load => HoldReason::Load,
    }
}

fn outside_model(why: Outside) -> OutsideReason {
    match why {
        Outside::NotLight => OutsideReason::NotLight,
        Outside::Kind => OutsideReason::Kind,
        Outside::Minutes => OutsideReason::Minutes,
        Outside::Runs => OutsideReason::Runs,
        Outside::Per30 => OutsideReason::Per30,
    }
}

/// 流し直しで重なりを見る割り当ての 1 行。
struct PastSlot {
    slot: Slot,
    /// 置いた時刻（ミリ秒）。Key と始まりの合う手の道の答えが在ればその時刻（host で置いた時刻）、無ければ DB に書いた時刻。
    placed_ms: i64,
    /// 消した時刻（ミリ秒）。
    removed_ms: Option<i64>,
}

impl PastSlot {
    /// その時刻に空けていなかったか: 置いた後で、消していない・いつまでが過ぎていない。
    fn held_at(&self, at_ms: i64) -> bool {
        self.placed_ms <= at_ms
            && self.removed_ms.is_none_or(|removed| removed > at_ms)
            && self.slot.until > at_ms / 1000
    }
}

/// DB の時刻の字をミリ秒にする。
fn stamp_millis(text: &str) -> Option<i64> {
    stamp_time(text).and_then(|at| at.to_millis().ok())
}

/// 間の頼みの重なりに要りうる割り当て（いつまでが間の始まりより後の物）を、1 度で読む。
/// いつまでの後に空けない時刻は見ない。
async fn past_slots(
    conn: &mut SqliteConnection,
    from_ms: i64,
    operation: &str,
) -> Result<Vec<PastSlot>, Failure> {
    let rows = sqlx::query(
        "select id, key, from_at, until_at, light, pair, kinds, created_at, removed_at,
           (select min(at_ms) from hand_answers
             where hand_answers.key = permits.key and hand_answers.permit_from = permits.from_at)
             as answered_ms
         from permits where until_at > ? order by from_at, id",
    )
    .bind(from_ms / 1000)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    rows.iter()
        .map(|row| {
            let created: String = row.try_get("created_at")?;
            let removed: Option<String> = row.try_get("removed_at")?;
            let answered: Option<i64> = row.try_get("answered_ms")?;
            let kinds: String = row.try_get("kinds")?;
            Ok(PastSlot {
                slot: Slot {
                    id: row.try_get("id")?,
                    key: row.try_get("key")?,
                    from: row.try_get("from_at")?,
                    until: row.try_get("until_at")?,
                    light: row.try_get("light")?,
                    pair: row.try_get("pair")?,
                    kinds: kinds.split(',').filter_map(Kind::parse).collect(),
                    held_until: None,
                    // 手の道の間の回は DB に無いので、軽い形の外の回は数えない（置き直しの判じは今までと同じ）。
                    unshaped_until: None,
                },
                // 読めない字の時刻は、初めから在った物・消していない物として数える（重なりを欠かさない側）。
                placed_ms: answered
                    .or_else(|| stamp_millis(&created))
                    .unwrap_or(i64::MIN),
                removed_ms: removed.as_deref().and_then(stamp_millis),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| Failure::db(operation, e))
}

pub async fn replay_hand_asks(
    db: Arc<Db>,
    input: ReplayHandAsksInput,
) -> Result<ReplayHandAsksOutput, ReplayHandAsksError> {
    const OP: &str = "ReplayHandAsks";
    let (from_ms, until_ms) = window(&input.from, &input.until)?;
    let lines: Lines = lines::from_model(&input.lines)?;
    let mut tx = db.read().begin().await.map_err(|e| Failure::db(OP, e))?;
    let scope = queue::scope_stored(&mut *tx, OP).await?;
    let ask_rows = sqlx::query(
        "select id, at_ms, key, project, what, minutes, load1 from hand_asks
         where at_ms >= ? and at_ms < ? order by at_ms, id",
    )
    .bind(from_ms)
    .bind(until_ms)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    // 間の頼みに結んだ答え（頼みより後の時刻の物も要るので、時刻では絞らない）。
    let answer_rows = sqlx::query(
        "select at_ms, key, project, how, ask_id, what, load1, minutes, permit_from, permit_until,
           light, raw, holds_pushes, kinds, runs, per30, retry_at, holding
         from hand_answers
         where ask_id in (select id from hand_asks where at_ms >= ? and at_ms < ?)
         order by at_ms, seq",
    )
    .bind(from_ms)
    .bind(until_ms)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    // 頼みごとに、割り当てを置いた答えが在ればそれ（初めの物）、無ければいちばん新しい答え。
    let mut answers: HashMap<String, StoredAnswer> = HashMap::new();
    for row in &answer_rows {
        let answer = stored_answer(row).map_err(|e| Failure::db(OP, e))?;
        let Some(id) = answer.model.ask.clone() else {
            continue;
        };
        let keep = answers
            .get(&id)
            .is_some_and(|known| known.placed || (!answer.placed && known.at_ms > answer.at_ms));
        if !keep {
            answers.insert(id, answer);
        }
    }

    let past = past_slots(&mut tx, from_ms, OP).await?;
    let mut items = Vec::with_capacity(ask_rows.len());
    for row in &ask_rows {
        let read = |e: sqlx::Error| Failure::db(OP, e);
        let id: String = row.try_get("id").map_err(read)?;
        let at_ms: i64 = row.try_get("at_ms").map_err(read)?;
        let key: String = row.try_get("key").map_err(read)?;
        let project: String = row.try_get("project").map_err(read)?;
        let what: String = row.try_get("what").map_err(read)?;
        let minutes: i64 = row.try_get("minutes").map_err(read)?;
        let load1: Option<f64> = row.try_get("load1").map_err(read)?;
        let answer = answers.remove(&id);
        // 頼みの形は、置いた割り当ての形から読む（置いた答えが無ければ、軽い割り当てで流せる形と確かめられない）。
        let shape = answer.as_ref().filter(|answer| answer.placed);
        let wanted = Wanted {
            light: shape.is_some_and(|answer| answer.light),
            kinds: shape.map(|answer| answer.kinds.clone()).unwrap_or_default(),
            minutes,
            runs: shape.and_then(|answer| answer.runs),
            per30: shape.and_then(|answer| answer.per30),
        };
        let env = Env {
            auto: true,
            patrol: true,
            usable: load1.is_some(),
            load1,
        };
        let slots: Vec<Slot> = past
            .iter()
            .filter(|permit| permit.held_at(at_ms))
            .map(|permit| permit.slot.clone())
            .collect();
        let mut item = HandReplay {
            ask: HandAsk {
                id,
                at: DateTime::from_millis(at_ms),
                key: key.clone(),
                project,
                what: what.clone(),
                minutes: i32::try_from(minutes).unwrap_or(i32::MAX),
                load1,
            },
            answer: answer.map(|answer| answer.model),
            outcome: AskOutcome::Waiting,
            hold: None,
            outside: None,
            from: None,
            until: None,
            holding: i32::try_from(slots.len()).unwrap_or(i32::MAX),
        };
        match gate(&scope, &wanted, 0, &env) {
            Some(hold) => {
                if hold.needs_keeper() {
                    item.outcome = AskOutcome::Keeper;
                }
                item.hold = Some(hold_model(&hold));
                if let Hold::Outside(whys) = &hold {
                    item.outside = Some(whys.iter().copied().map(outside_model).collect());
                }
            }
            None => {
                let (runs, per30) = granted_counts(&scope, &wanted);
                let runs = runs.min(i64::from(lines.max_runs));
                let ask = permit::Ask {
                    key,
                    what,
                    minutes,
                    start: None,
                    light: true,
                    pair: false,
                    raw: false,
                    holds_pushes: false,
                    kinds: wanted.kinds.clone(),
                    runs: Some(runs),
                    per30: Some(per30.min(runs)),
                    load1,
                };
                match place(at_ms / 1000, &slots, &ask, &lines) {
                    Ok(Placed::Yes { from, until }) => {
                        item.outcome = AskOutcome::Placed;
                        item.from = Some(DateTime::from_secs(from));
                        item.until = Some(DateTime::from_secs(until));
                    }
                    Ok(Placed::Busy { .. } | Placed::Running { .. }) => {
                        item.hold = Some(HoldReason::Busy);
                    }
                    Ok(Placed::Load { .. }) => item.hold = Some(HoldReason::PairLoad),
                    // 置く形の確かめで断られた頼み（線の値より長い など）は、環境の受け持ちの判じへ回す。
                    Err(_) => {
                        item.outcome = AskOutcome::Keeper;
                        item.hold = Some(HoldReason::Outside);
                        item.outside = Some(Vec::new());
                    }
                }
            }
        }
        items.push(item);
    }
    Ok(ReplayHandAsksOutput {
        items,
        scope: queue::scope_model(&scope),
        now: DateTime::from_millis(db::now_millis()),
    })
}
