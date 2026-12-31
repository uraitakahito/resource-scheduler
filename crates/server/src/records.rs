//! 記録をまとめて出す・判じないで入れる。
//!
//! - 出す（[`export_records`]）: 今効いている・先の割り当てと、流れている回を、同じ時点で読む
//!   （手の道へ切り替える時に、host の file に置く元）。
//! - 入れる（[`import_records`]）: host の file の仕組みが書いた割り当てと回を、判じないで入れる
//!   （写しの送りと、手の道から戻す時）。受けるのは「手の道の間」だけ。サービスの道の間は、
//!   push の確かめの回（割り当てを取らない回）だけを受ける。
//! - 同じ記録を 2 度入れても、行は増えない: 割り当ては Key と始まり（消した記録は、消した時刻も）、
//!   回は id で同じ物と見る。
use std::collections::HashSet;
use std::sync::Arc;

use aws_smithy_types::DateTime;
use resource_scheduler_core::permit::check_names;
use resource_scheduler_core::run::Mode;
use resource_scheduler_sdk::error::{ExportRecordsError, ImportRecordsError};
use resource_scheduler_sdk::input::{ExportRecordsInput, ImportRecordsInput};
use resource_scheduler_sdk::model::{PermitRecord, RemoveHow, RunEndedHow, RunMode, RunRecord};
use resource_scheduler_sdk::output::{ExportRecordsOutput, ImportRecordsOutput};
use sqlx::{Row, SqliteConnection};

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::permits::{self, WHAT_MAX, kind_core, one_line};
use crate::runs::{self, amount, line, optional, run_id};
use crate::{lines, mode};

/// 1 度に入れられる割り当て・回の数の上限（それぞれ）。
const RECORDS_MAX: usize = 2000;

pub async fn export_records(
    db: Arc<Db>,
    _input: ExportRecordsInput,
) -> Result<ExportRecordsOutput, ExportRecordsError> {
    const OP: &str = "ExportRecords";
    // 読む接続の transaction（割り当てと回を、同じ時点で読む）。
    let mut tx = db.read().begin().await.map_err(|e| Failure::db(OP, e))?;
    let now_ms = db::now_millis();
    let manual = mode::is_manual(&mut *tx, OP).await?;
    let lines = lines::stored(&mut *tx, OP).await?;
    let held = permits::holding(&mut tx, now_ms, lines.as_ref(), OP).await?;
    let running = runs::running(&mut tx, now_ms, lines.as_ref(), OP).await?;
    Ok(ExportRecordsOutput {
        manual,
        permits: held.iter().map(permits::Stored::model).collect(),
        runs: running,
        now: DateTime::from_millis(now_ms),
    })
}

/// 入れる割り当て（確かめた後の形）。
struct NewPermit {
    key: String,
    project: String,
    what: String,
    from: i64,
    until: i64,
    light: bool,
    raw: bool,
    holds_pushes: bool,
    kinds: String,
    runs: Option<i64>,
    per30: Option<i64>,
    /// 消した時刻の字と、消し方。
    removed: Option<(String, &'static str)>,
}

/// 入れる回（確かめた後の形）。
struct NewRun {
    id: String,
    key: String,
    project: String,
    role: Option<String>,
    kind: String,
    mode: Mode,
    at_ms: i64,
    permit_from: Option<i64>,
    light: bool,
    worktree: String,
    real_worktree: String,
    repo: Option<String>,
    dir: String,
    shape: String,
    print: String,
    target: Option<String>,
    command: String,
    load1: f64,
    pid: Option<i64>,
    pid_started: Option<String>,
    idle: bool,
    beat_ms: Option<i64>,
    end: Option<NewEnd>,
}

/// 回の終わり。
struct NewEnd {
    at_ms: i64,
    how: &'static str,
    seconds: Option<f64>,
    status: Option<i64>,
    signal: Option<String>,
    stopped: Option<String>,
    stuck: bool,
    built: Option<f64>,
}

/// 時刻をミリ秒にする。
fn millis(name: &str, at: &DateTime) -> Result<i64, Failure> {
    at.to_millis()
        .ok()
        .filter(|ms| *ms >= 0)
        .ok_or_else(|| Failure::invalid(format!("{name} が時刻として読めない")))
}

/// 1 以上の数。
fn count(name: &str, value: Option<i32>) -> Result<Option<i64>, Failure> {
    match value {
        Some(v) if v < 1 => Err(Failure::invalid(format!("{name} は 1 以上"))),
        other => Ok(other.map(i64::from)),
    }
}

fn read_permit(record: &PermitRecord) -> Result<NewPermit, Failure> {
    let key = one_line("key", &record.key)?;
    let what = record.what.trim().to_owned();
    check_names(&key, &what).map_err(|refused| Failure::invalid(refused.0))?;
    if what.chars().count() > WHAT_MAX {
        return Err(Failure::invalid(format!("what は {WHAT_MAX} 字まで")));
    }
    let (from, until) = (record.from.secs(), record.until.secs());
    if from < 0 || until <= from {
        return Err(Failure::invalid("until は from より後にする"));
    }
    let removed = match (&record.removed, &record.removed_how) {
        (Some(at), Some(how)) => Some((
            db::stamp(u64::try_from(millis("removed", at)?).unwrap_or(0)),
            match how {
                RemoveHow::End => "end",
                RemoveHow::Cancel => "cancel",
            },
        )),
        (None, None) => None,
        _ => {
            return Err(Failure::invalid(
                "removed と removedHow は、両方書くか、どちらも書かない",
            ));
        }
    };
    let mut kinds: Vec<_> = record.kinds.iter().flatten().map(kind_core).collect();
    kinds.sort_unstable();
    kinds.dedup();
    Ok(NewPermit {
        key,
        project: one_line("project", &record.project)?,
        what,
        from,
        until,
        light: record.light.unwrap_or(false),
        raw: record.raw.unwrap_or(false),
        holds_pushes: record.holds_pushes.unwrap_or(false),
        kinds: kinds
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>()
            .join(","),
        runs: count("runs", record.runs)?,
        per30: count("per30", record.per30)?,
        removed,
    })
}

fn read_run(record: &RunRecord) -> Result<NewRun, Failure> {
    let mode = match record.mode {
        RunMode::Permit => Mode::Permit,
        RunMode::Short => Mode::Short,
        RunMode::Raw => Mode::Raw,
        RunMode::Push => Mode::Push,
    };
    let needs_permit = matches!(mode, Mode::Permit | Mode::Raw);
    let permit_from = record.permit_from.as_ref().map(DateTime::secs);
    if needs_permit && permit_from.is_none() {
        return Err(Failure::invalid(
            "mode が permit・raw の回は、permitFrom（割り当ての始まり）が要る",
        ));
    }
    let end = match (&record.ended, &record.ended_how) {
        (Some(at), how) => Some(NewEnd {
            at_ms: millis("ended", at)?,
            how: match how {
                Some(RunEndedHow::Gone) => "gone",
                Some(RunEndedHow::End) | None => "end",
            },
            seconds: record.seconds.map(|v| amount("seconds", v)).transpose()?,
            status: record.status.map(i64::from),
            signal: optional("signal", record.signal.as_deref())?,
            stopped: optional("stopped", record.stopped.as_deref())?,
            stuck: record.stuck.unwrap_or(false),
            built: record.built.map(|v| amount("built", v)).transpose()?,
        }),
        (None, None) => None,
        (None, Some(_)) => return Err(Failure::invalid("endedHow は、ended と一緒に書く")),
    };
    let worktree = line("worktree", &record.worktree, false)?;
    Ok(NewRun {
        id: run_id(&record.id)?,
        key: one_line("key", &record.key)?,
        project: one_line("project", &record.project)?,
        role: record
            .role
            .as_deref()
            .map(|role| one_line("role", role))
            .transpose()?,
        kind: one_line("kind", &record.kind)?,
        mode,
        at_ms: millis("at", &record.at)?,
        permit_from: permit_from.filter(|_| needs_permit),
        light: record.light.unwrap_or(false),
        real_worktree: match record.real_worktree.as_deref() {
            Some(real) => line("realWorktree", real, false)?,
            None => worktree.clone(),
        },
        worktree,
        repo: optional("repo", record.repo.as_deref())?,
        dir: line("dir", &record.dir, false)?,
        shape: line("shape", &record.shape, false)?,
        print: line("print", record.print.as_deref().unwrap_or(""), true)?,
        target: optional("target", record.target.as_deref())?,
        command: line("command", &record.command, false)?,
        load1: amount("load1", record.load1.unwrap_or(0.0))?,
        pid: record.pid,
        pid_started: record
            .pid_started
            .as_deref()
            .map(|text| one_line("pidStarted", text))
            .transpose()?,
        idle: record.idle.unwrap_or(false),
        beat_ms: record
            .beat
            .as_ref()
            .map(|at| millis("beat", at))
            .transpose()?,
        end,
    })
}

/// 誤りの字の頭に、どの記録かを付ける。
fn at(label: String, failure: Failure) -> Failure {
    match failure {
        Failure::Invalid(message) => Failure::Invalid(format!("{label}: {message}")),
        other => other,
    }
}

/// Key と始まりの合う割り当ての行（番号・消した時刻の字・消し方）。古い順。
async fn same_permits(
    conn: &mut SqliteConnection,
    key: &str,
    from: i64,
    operation: &str,
) -> Result<Vec<(i64, Option<String>, Option<String>)>, Failure> {
    let rows = sqlx::query(
        "select id, removed_at, removed_how from permits where key = ? and from_at = ? order by id",
    )
    .bind(key)
    .bind(from)
    .fetch_all(conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("id")?,
                row.try_get("removed_at")?,
                row.try_get("removed_how")?,
            ))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| Failure::db(operation, e))
}

/// 回を結ぶ割り当ての行: Key と始まりの合う、始まる前に取り消していない行のいちばん新しい物
/// （取り消した割り当てに、回は無い）。
async fn permit_of_run(
    conn: &mut SqliteConnection,
    key: &str,
    from: i64,
    operation: &str,
) -> Result<Option<i64>, Failure> {
    sqlx::query_scalar(
        "select id from permits
         where key = ? and from_at = ? and (removed_how is null or removed_how <> 'cancel')
         order by id desc limit 1",
    )
    .bind(key)
    .bind(from)
    .fetch_optional(conn)
    .await
    .map_err(|e| Failure::db(operation, e))
}

/// 割り当てを 1 つ入れる。番号と、新しく足したかを返す。
///
/// Key と始まりの合う行のうち、どれに当てるか:
/// - 消した記録は、消した時刻も同じ行が在れば、もう入っている。
/// - まだ消していない行が在れば、記録の中身に替える（消した記録なら、消した事にする）。
/// - 始まってから終えた（`end`）行だけが在れば、遅れて届いた古い記録として受け流す
///   （始まった割り当ては、同じ始まりで置き直せない）。
/// - 始まる前に取り消した（`cancel`）行だけが在る・行が無い時は、新しい行にする（置き直し）。
async fn put_permit(
    conn: &mut SqliteConnection,
    permit: &NewPermit,
    by: &str,
    operation: &str,
) -> Result<(i64, bool), Failure> {
    let (how, removed_at) = match &permit.removed {
        Some((at, how)) => (Some(*how), Some(at.as_str())),
        None => (None, None),
    };
    let removed_by = removed_at.map(|_| by);
    let rows = same_permits(conn, &permit.key, permit.from, operation).await?;
    if let Some(at) = removed_at
        && let Some((id, _, _)) = rows.iter().find(|(_, old, _)| old.as_deref() == Some(at))
    {
        return Ok((*id, false));
    }
    let live = rows.iter().find(|(_, at, _)| at.is_none());
    let ended = rows
        .iter()
        .rev()
        .find(|(_, _, how)| how.as_deref() == Some("end"));
    if let Some((id, _, _)) = live {
        sqlx::query(
            "update permits set project = ?, what = ?, until_at = ?, light = ?, raw = ?,
               holds_pushes = ?, kinds = ?, runs = ?, per30 = ?, removed_at = ?, removed_how = ?,
               removed_by = ?
             where id = ?",
        )
        .bind(&permit.project)
        .bind(&permit.what)
        .bind(permit.until)
        .bind(permit.light)
        .bind(permit.raw)
        .bind(permit.holds_pushes)
        .bind(&permit.kinds)
        .bind(permit.runs)
        .bind(permit.per30)
        .bind(removed_at)
        .bind(how)
        .bind(removed_by)
        .bind(*id)
        .execute(&mut *conn)
        .await
        .map_err(|e| Failure::db(operation, e))?;
        return Ok((*id, false));
    }
    if let Some((id, _, _)) = ended {
        return Ok((*id, false));
    }
    let id: i64 = sqlx::query_scalar(
        "insert into permits (key, project, what, from_at, until_at, light, raw, holds_pushes,
           kinds, runs, per30, created_at, created_by, removed_at, removed_how, removed_by)
         values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) returning id",
    )
    .bind(&permit.key)
    .bind(&permit.project)
    .bind(&permit.what)
    .bind(permit.from)
    .bind(permit.until)
    .bind(permit.light)
    .bind(permit.raw)
    .bind(permit.holds_pushes)
    .bind(&permit.kinds)
    .bind(permit.runs)
    .bind(permit.per30)
    .bind(db::now())
    .bind(by)
    .bind(removed_at)
    .bind(how)
    .bind(removed_by)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    Ok((id, true))
}

/// 並べなかった割り当てを、消した事にする。消した数を返す。
///
/// 見るのは、出す操作（[`export_records`]）と同じ集まり: 今効いている・先の割り当てと、いつまでを過ぎても
/// 流れている回が在るので空けていない割り当て。
async fn drop_unlisted(
    conn: &mut SqliteConnection,
    listed: &HashSet<i64>,
    now_ms: i64,
    by: &str,
    operation: &str,
) -> Result<usize, Failure> {
    let now = now_ms / 1000;
    let lines = lines::stored(&mut *conn, operation).await?;
    let held = permits::holding(conn, now_ms, lines.as_ref(), operation).await?;
    let mut dropped = 0;
    for permit in &held {
        let (id, from) = (permit.id, permit.starts());
        if listed.contains(&id) {
            continue;
        }
        // 始まった割り当ては終えた、まだの割り当ては取り消した、と記す。
        sqlx::query(
            "update permits set removed_at = ?, removed_how = ?, removed_by = ?
             where id = ? and removed_at is null",
        )
        .bind(db::now())
        .bind(if from <= now { "end" } else { "cancel" })
        .bind(by)
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(|e| Failure::db(operation, e))?;
        dropped += 1;
    }
    Ok(dropped)
}

/// 回を 1 つ入れる。新しく足したかを返す。
async fn put_run(
    conn: &mut SqliteConnection,
    run: &NewRun,
    by: &str,
    operation: &str,
) -> Result<bool, Failure> {
    let end = run.end.as_ref();
    if let Some(old) = runs::find(&mut *conn, &run.id, operation).await? {
        if old.key() != run.key {
            return Err(Failure::invalid("同じ id の回が、別の Key で在る"));
        }
        // 流し方の違う回は替えない（サービスの道の間に、push の回の記録で、割り当ての内の回を終わった事に
        // させない。結ぶ割り当ても、在る回では引き直さない）。
        if old.mode() != run.mode {
            return Err(Failure::invalid("同じ id の回が、別の mode で在る"));
        }
        // 終わった回は替えない（遅れて届いた古い記録で、終わりを消さない）。
        if old.ended() {
            return Ok(false);
        }
        sqlx::query(
            "update runs set pid = coalesce(?, pid), pid_started = coalesce(?, pid_started),
               idle = ?, beat_ms = ?, ended_ms = ?, ended_how = ?, seconds = ?, status = ?,
               signal = ?, stopped = ?, stuck = ?, built = ?, ended_by = ?,
               unknown_ms = case when ? then null else unknown_ms end
             where id = ? and ended_ms is null",
        )
        .bind(run.pid)
        .bind(&run.pid_started)
        .bind(run.idle)
        // 心拍は、新しい方を残す。
        .bind(old.beat_ms().max(run.beat_ms))
        .bind(end.map(|end| end.at_ms))
        .bind(end.map(|end| end.how))
        .bind(end.and_then(|end| end.seconds))
        .bind(end.and_then(|end| end.status))
        .bind(end.and_then(|end| end.signal.as_deref()))
        .bind(end.and_then(|end| end.stopped.as_deref()))
        .bind(end.is_some_and(|end| end.stuck))
        .bind(end.and_then(|end| end.built))
        .bind(end.map(|_| by))
        // 前より新しい心拍が届いたら、「分からない」の印を消す（心拍の操作と同じ扱い）。
        .bind(run.beat_ms > old.beat_ms())
        .bind(&run.id)
        .execute(&mut *conn)
        .await
        .map_err(|e| Failure::db(operation, e))?;
        return Ok(false);
    }
    let permit = match run.permit_from {
        Some(from) => match permit_of_run(conn, &run.key, from, operation).await? {
            Some(id) => Some(id),
            None => {
                return Err(Failure::invalid(
                    "Key と permitFrom の合う割り当てが無い（先に permits で入れる）",
                ));
            }
        },
        None => None,
    };
    sqlx::query(
        "insert into runs (id, key, project, role, kind, mode, at_ms, permit_id, light, worktree,
           real_worktree, repo, dir, shape, print, target, command, load1, pid, pid_started, idle,
           beat_ms, ended_ms, ended_how, seconds, status, signal, stopped, stuck, built,
           created_at, created_by, ended_by)
         values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
           ?, ?, ?, ?, ?, ?)",
    )
    .bind(&run.id)
    .bind(&run.key)
    .bind(&run.project)
    .bind(&run.role)
    .bind(&run.kind)
    .bind(run.mode.as_str())
    .bind(run.at_ms)
    .bind(permit)
    .bind(run.light)
    .bind(&run.worktree)
    .bind(&run.real_worktree)
    .bind(&run.repo)
    .bind(&run.dir)
    .bind(&run.shape)
    .bind(&run.print)
    .bind(&run.target)
    .bind(&run.command)
    .bind(run.load1)
    .bind(run.pid)
    .bind(&run.pid_started)
    .bind(run.idle)
    .bind(run.beat_ms)
    .bind(end.map(|end| end.at_ms))
    .bind(end.map(|end| end.how))
    .bind(end.and_then(|end| end.seconds))
    .bind(end.and_then(|end| end.status))
    .bind(end.and_then(|end| end.signal.as_deref()))
    .bind(end.and_then(|end| end.stopped.as_deref()))
    .bind(end.is_some_and(|end| end.stuck))
    .bind(end.and_then(|end| end.built))
    .bind(db::now())
    .bind(by)
    .bind(end.map(|_| by))
    .execute(&mut *conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    Ok(true)
}

pub async fn import_records(
    db: Arc<Db>,
    input: ImportRecordsInput,
) -> Result<ImportRecordsOutput, ImportRecordsError> {
    const OP: &str = "ImportRecords";
    let by = one_line("by", &input.by)?;
    let replace = input.replace_permits.unwrap_or(false);
    let permit_records = input.permits.unwrap_or_default();
    let run_records = input.runs.unwrap_or_default();
    if permit_records.len() > RECORDS_MAX || run_records.len() > RECORDS_MAX {
        return Err(
            Failure::invalid(format!("permits・runs は、それぞれ {RECORDS_MAX} 個まで")).into(),
        );
    }
    let new_permits = permit_records
        .iter()
        .enumerate()
        .map(|(i, record)| read_permit(record).map_err(|e| at(format!("permits[{i}]"), e)))
        .collect::<Result<Vec<_>, _>>()?;
    let new_runs = run_records
        .iter()
        .enumerate()
        .map(|(i, record)| {
            read_run(record).map_err(|e| at(format!("runs[{i}]（{}）", record.id), e))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    let manual = mode::is_manual(&mut *tx, OP).await?;
    // サービスの道の間は、host が判じて流した回だけを受ける: push の確かめの回と、素で打つ印の割り当てで守りが
    // 通した回（判じを通らない割り当てと、流れている回・長さの覚えに効く回を、正の DB に混ぜない）。
    let only_host_judged = new_permits.is_empty()
        && !replace
        && new_runs
            .iter()
            .all(|run| matches!(run.mode, Mode::Push | Mode::Raw));
    if !manual && !only_host_judged {
        return Err(Failure::NotManual.into());
    }
    let now_ms = db::now_millis();
    let mut listed = HashSet::new();
    let mut permits_added = 0;
    for (i, permit) in new_permits.iter().enumerate() {
        let (id, added) = put_permit(&mut tx, permit, &by, OP)
            .await
            .map_err(|e| at(format!("permits[{i}]"), e))?;
        listed.insert(id);
        permits_added += usize::from(added);
    }
    let permits_removed = if replace {
        drop_unlisted(&mut tx, &listed, now_ms, &by, OP).await?
    } else {
        0
    };
    let mut runs_added = 0;
    for (i, run) in new_runs.iter().enumerate() {
        let added = put_run(&mut tx, run, &by, OP)
            .await
            .map_err(|e| at(format!("runs[{i}]（{}）", run.id), e))?;
        runs_added += usize::from(added);
    }
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    tracing::info!(
        by,
        manual,
        permits = new_permits.len(),
        permits_added,
        permits_removed,
        runs = new_runs.len(),
        runs_added,
        "記録を、判じないで入れた"
    );
    let number = |value: usize| i32::try_from(value).unwrap_or(i32::MAX);
    Ok(ImportRecordsOutput {
        manual,
        permits_added: number(permits_added),
        permits_known: number(new_permits.len() - permits_added),
        permits_removed: number(permits_removed),
        runs_added: number(runs_added),
        runs_known: number(new_runs.len() - runs_added),
        now: DateTime::from_millis(now_ms),
    })
}
