//! 回（CPU 負荷の高い命令 1 度の流し）を始める・心拍・終える・読む。
//!
//! 始めてよいかの判じ（[`resource_scheduler_core::run::decide`]）と、始まりの書き込みは、1 つの transaction でする
//! （書く接続は 1 本なので、同じ時に 2 つ届いても、後の者は先の者が記した回を見て判じる）。
use std::sync::Arc;

use aws_smithy_types::DateTime;
use resource_scheduler_core::lines::Lines;
use resource_scheduler_core::patrol::beat_lost;
use resource_scheduler_core::permit::Kind;
use resource_scheduler_core::run::{
    Begin, Code, Ended, Mode, Past, Proc, SHOT, ShortWhy, Shot, Verdict, Why, decide, decide_shot,
    light_stop, own_permit,
};
use resource_scheduler_sdk::error::{
    BeatRunError, BeginRunError, BeginShotError, EndRunError, ListRunsError, ReportGoneError,
};
use resource_scheduler_sdk::input::{
    BeatRunInput, BeginRunInput, BeginShotInput, EndRunInput, ListRunsInput, ReportGoneInput,
};
use resource_scheduler_sdk::model::{
    self, BeginOutcome, RefusalCode, RefusalReason, RunEndedHow, RunMode,
};
use resource_scheduler_sdk::output::{
    BeatRunOutput, BeginRunOutput, BeginShotOutput, EndRunOutput, ListRunsOutput, ReportGoneOutput,
};
use sqlx::{Row, Sqlite, SqliteConnection};

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::lines;
use crate::mode;
use crate::notices;
use crate::permits::{self, kind_core, one_line};

/// 回の id の長さ。
const ID_MIN: usize = 8;
const ID_MAX: usize = 64;
/// path・型・指紋・命令の字の長さの上限。
const TEXT_MAX: usize = 1000;
/// 並び（ps の process・居ないと確かめた回）の数の上限。
const LIST_MAX: usize = 200;

/// DB の回の 1 行。
#[derive(Clone, Debug)]
pub(crate) struct Stored {
    id: String,
    key: String,
    project: String,
    role: Option<String>,
    kind: String,
    mode: Mode,
    at_ms: i64,
    permit_id: Option<i64>,
    /// 割り当ての始まり（秒）。DB の欄でなく、割り当ての行から読む。
    permit_from: Option<i64>,
    light: bool,
    worktree: String,
    real_worktree: String,
    repo: Option<String>,
    dir: String,
    shape: String,
    print: String,
    target: Option<String>,
    /// 軽い形で流した回（local-91 の C）。
    shaped: bool,
    /// 始める時に決めた長さの上限（秒）。
    cap_secs: Option<i64>,
    /// 流れている間の 1 分の load の最大。
    load_max: Option<f64>,
    command: String,
    load1: f64,
    pid: Option<i64>,
    pid_started: Option<String>,
    idle: bool,
    beat_ms: Option<i64>,
    /// 心拍が切れて、流れているか分からないと見た時刻。
    unknown_ms: Option<i64>,
    ended_ms: Option<i64>,
    gone: bool,
    seconds: Option<f64>,
    status: Option<i64>,
    signal: Option<String>,
    stopped: Option<String>,
    stuck: bool,
    built: Option<f64>,
}

/// 読む欄の並び（SQL の字に埋める。SQL は字の定数だけで組む）。
macro_rules! columns {
    () => {
        "id, key, project, role, kind, mode, at_ms, permit_id, light, worktree, real_worktree, repo, dir,
         shape, print,
         target, command, load1, pid, pid_started, idle, beat_ms, ended_ms, ended_how, seconds, status,
         signal, stopped, stuck, built, unknown_ms, shaped, cap_secs, load_max,
         (select from_at from permits where permits.id = runs.permit_id) as permit_from"
    };
}

impl Stored {
    fn read(row: &sqlx::sqlite::SqliteRow) -> Result<Stored, sqlx::Error> {
        let mode: String = row.try_get("mode")?;
        let ended_how: Option<String> = row.try_get("ended_how")?;
        Ok(Stored {
            id: row.try_get("id")?,
            key: row.try_get("key")?,
            project: row.try_get("project")?,
            role: row.try_get("role")?,
            kind: row.try_get("kind")?,
            mode: Mode::parse(&mode).ok_or_else(|| sqlx::Error::ColumnDecode {
                index: "mode".to_owned(),
                source: format!("知らない mode: {mode}").into(),
            })?,
            at_ms: row.try_get("at_ms")?,
            permit_id: row.try_get("permit_id")?,
            permit_from: row.try_get("permit_from")?,
            light: row.try_get("light")?,
            worktree: row.try_get("worktree")?,
            real_worktree: row.try_get("real_worktree")?,
            repo: row.try_get("repo")?,
            dir: row.try_get("dir")?,
            shape: row.try_get("shape")?,
            print: row.try_get("print")?,
            target: row.try_get("target")?,
            shaped: row.try_get("shaped")?,
            cap_secs: row.try_get("cap_secs")?,
            load_max: row.try_get("load_max")?,
            command: row.try_get("command")?,
            load1: row.try_get("load1")?,
            pid: row.try_get("pid")?,
            pid_started: row.try_get("pid_started")?,
            idle: row.try_get("idle")?,
            beat_ms: row.try_get("beat_ms")?,
            unknown_ms: row.try_get("unknown_ms")?,
            ended_ms: row.try_get("ended_ms")?,
            gone: ended_how.as_deref() == Some("gone"),
            seconds: row.try_get("seconds")?,
            status: row.try_get("status")?,
            signal: row.try_get("signal")?,
            stopped: row.try_get("stopped")?,
            stuck: row.try_get("stuck")?,
            built: row.try_get("built")?,
        })
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    pub(crate) fn permit_id(&self) -> Option<i64> {
        self.permit_id
    }

    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    pub(crate) fn ended(&self) -> bool {
        self.ended_ms.is_some()
    }

    pub(crate) fn beat_ms(&self) -> Option<i64> {
        self.beat_ms
    }

    /// 判じに使う形。host が「居ない」と確かめただけの回は、長さの覚えにしない（止めた回と同じ扱い）。
    pub(crate) fn past(&self) -> Past {
        Past {
            id: self.id.clone(),
            key: self.key.clone(),
            kind: self.kind.clone(),
            mode: self.mode,
            at_ms: self.at_ms,
            permit: self.permit_id,
            light: self.light,
            worktree: self.worktree.clone(),
            real_worktree: self.real_worktree.clone(),
            repo: self.repo.clone(),
            dir: self.dir.clone(),
            shape: self.shape.clone(),
            print: self.print.clone(),
            target: self.target.clone(),
            shaped: self.shaped,
            cap: self.cap_secs,
            idle: self.idle,
            end: self.ended_ms.map(|_| Ended {
                seconds: self.seconds.unwrap_or(0.0),
                zero: self.status == Some(0),
                stopped: self.stopped.is_some() || self.gone,
                stuck: self.stuck,
                built: self.built,
            }),
        }
    }

    fn model(&self) -> model::Run {
        model::Run {
            id: self.id.clone(),
            key: self.key.clone(),
            project: self.project.clone(),
            role: self.role.clone(),
            kind: self.kind.clone(),
            mode: match self.mode {
                Mode::Permit => RunMode::Permit,
                Mode::Short => RunMode::Short,
                Mode::Raw => RunMode::Raw,
                Mode::Push => RunMode::Push,
            },
            at: DateTime::from_millis(self.at_ms),
            permit: self.permit_id,
            permit_from: self.permit_from.map(DateTime::from_secs),
            light: self.light,
            shaped: self.shaped,
            cap: self.cap_secs.and_then(|cap| i32::try_from(cap).ok()),
            load_max: self.load_max,
            worktree: self.worktree.clone(),
            real_worktree: self.real_worktree.clone(),
            repo: self.repo.clone(),
            dir: self.dir.clone(),
            shape: self.shape.clone(),
            print: self.print.clone(),
            target: self.target.clone(),
            command: self.command.clone(),
            load1: self.load1,
            pid: self.pid,
            pid_started: self.pid_started.clone(),
            idle: self.idle,
            beat: self.beat_ms.map(DateTime::from_millis),
            unknown: self.unknown_ms.map(DateTime::from_millis),
            ended: self.ended_ms.map(DateTime::from_millis),
            ended_how: self.ended_ms.map(|_| {
                if self.gone {
                    RunEndedHow::Gone
                } else {
                    RunEndedHow::End
                }
            }),
            seconds: self.seconds,
            status: self.status.and_then(|status| i32::try_from(status).ok()),
            signal: self.signal.clone(),
            stopped: self.stopped.clone(),
            stuck: self.stuck,
            built: self.built,
        }
    }
}

fn read_all(rows: &[sqlx::sqlite::SqliteRow], operation: &str) -> Result<Vec<Stored>, Failure> {
    rows.iter()
        .map(Stored::read)
        .collect::<Result<_, _>>()
        .map_err(|e| Failure::db(operation, e))
}

/// 回の id（英数字と `-` の [`ID_MIN`] 字から [`ID_MAX`] 字）。
pub(crate) fn run_id(text: &str) -> Result<String, Failure> {
    let ok = (ID_MIN..=ID_MAX).contains(&text.len())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !ok {
        return Err(Failure::invalid(format!(
            "id は、英数字と - の {ID_MIN} 字から {ID_MAX} 字にする"
        )));
    }
    Ok(text.to_owned())
}

/// 改行を含まない、[`TEXT_MAX`] 字までの 1 行（`empty` が真なら、空でもよい）。
pub(crate) fn line(name: &str, text: &str, empty: bool) -> Result<String, Failure> {
    let text = text.trim();
    if (text.is_empty() && !empty) || text.contains(['\n', '\r']) || text.chars().count() > TEXT_MAX
    {
        return Err(Failure::invalid(format!(
            "{name} は、改行を含まない {TEXT_MAX} 字までの 1 行にする"
        )));
    }
    Ok(text.to_owned())
}

pub(crate) fn optional(name: &str, text: Option<&str>) -> Result<Option<String>, Failure> {
    text.map(|text| line(name, text, false)).transpose()
}

/// 0 以上の、数として読める値。
pub(crate) fn amount(name: &str, value: f64) -> Result<f64, Failure> {
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(Failure::invalid(format!("{name} は 0 以上の数にする")))
    }
}

/// id で 1 行読む。
pub(crate) async fn find<'e, E>(
    executor: E,
    id: &str,
    operation: &str,
) -> Result<Option<Stored>, Failure>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let row = sqlx::query(concat!("select ", columns!(), " from runs where id = ?"))
        .bind(id)
        .fetch_optional(executor)
        .await
        .map_err(|e| Failure::db(operation, e))?;
    row.as_ref()
        .map(Stored::read)
        .transpose()
        .map_err(|e| Failure::db(operation, e))
}

/// id の回を、API の形で読む。
pub(crate) async fn model_of(
    conn: &mut SqliteConnection,
    id: &str,
    operation: &str,
) -> Result<Option<model::Run>, Failure> {
    Ok(find(conn, id, operation).await?.as_ref().map(Stored::model))
}

/// 割り当ての内の、流れていると読む回（終わりが無いか、止めきれなかった process が残る）。
pub(crate) async fn open_in_permits(
    conn: &mut SqliteConnection,
    operation: &str,
) -> Result<Vec<Stored>, Failure> {
    let rows = sqlx::query(concat!(
        "select ",
        columns!(),
        " from runs
          where mode = 'permit' and permit_id is not null and (ended_ms is null or stuck = 1)
          order by at_ms, rowid"
    ))
    .fetch_all(conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    read_all(&rows, operation)
}

/// [`open_in_permits`] のうち、割り当てのいつまでを過ぎていて、上限の知らせをまだ控えていない回。
pub(crate) async fn past_their_permit(
    conn: &mut SqliteConnection,
    now_ms: i64,
    operation: &str,
) -> Result<Vec<Stored>, Failure> {
    let rows = sqlx::query(concat!(
        "select ",
        columns!(),
        " from runs
          where mode = 'permit' and (ended_ms is null or stuck = 1)
            and permit_id in (select id from permits where until_at <= ?)
            and id not in (select run_id from notices where kind = 'runOverCap' and run_id is not null)
          order by at_ms, rowid"
    ))
    .bind(now_ms / 1000)
    .fetch_all(conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    read_all(&rows, operation)
}

/// 心拍が切れた回に「分からない」の印を付け、知らせを控える（見回りが呼ぶ）。印を付けた数を返す。
///
/// 見るのは、終わりの無い回（素の回は、心拍も終わりも届かないので見ない）。空けるかは変えない: 割り当ては、
/// 今までどおり回の長さの上限まで空けない。host で process を確かめるのは、知らせを受けた側。
pub(crate) async fn mark_unknown(
    conn: &mut SqliteConnection,
    now_ms: i64,
    since_ms: i64,
    operation: &str,
) -> Result<usize, Failure> {
    let rows = sqlx::query(
        "select id, key, permit_id, coalesce(beat_ms, at_ms) as last_ms from runs
         where ended_ms is null and mode <> 'raw' and unknown_ms is null
         order by at_ms, rowid",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    let mut marked = 0;
    for row in &rows {
        let get = |e| Failure::db(operation, e);
        let last_ms: i64 = row.try_get("last_ms").map_err(get)?;
        if !beat_lost(now_ms, last_ms, since_ms) {
            continue;
        }
        let id: String = row.try_get("id").map_err(get)?;
        let key: String = row.try_get("key").map_err(get)?;
        let permit: Option<i64> = row.try_get("permit_id").map_err(get)?;
        sqlx::query("update runs set unknown_ms = ? where id = ?")
            .bind(now_ms)
            .bind(&id)
            .execute(&mut *conn)
            .await
            .map_err(|e| Failure::db(operation, e))?;
        // 同じ回の知らせは 1 度だけ（心拍が戻って、また切れた回は、印だけを付け直す）。
        sqlx::query(
            "insert into notices (kind, at_ms, key, run_id, permit_id, created_at)
             values ('runUnknown', ?, ?, ?, ?, ?) on conflict do nothing",
        )
        .bind(now_ms)
        .bind(&key)
        .bind(&id)
        .bind(permit)
        .bind(db::now())
        .execute(&mut *conn)
        .await
        .map_err(|e| Failure::db(operation, e))?;
        tracing::warn!(run = %id, key = %key, "心拍が切れたので、回を「分からない」にした");
        marked += 1;
    }
    Ok(marked)
}

fn refusal_code(code: Code) -> RefusalCode {
    match code {
        Code::Busy => RefusalCode::Busy,
        Code::Spent => RefusalCode::Spent,
        Code::NoPermit => RefusalCode::NoPermit,
    }
}

fn count(value: usize) -> Option<i32> {
    Some(i32::try_from(value).unwrap_or(i32::MAX))
}

fn limit(value: i64) -> Option<i32> {
    Some(i32::try_from(value).unwrap_or(i32::MAX))
}

/// 断りを API の形にする。割り当てと回は、判じに使った並びから引く。
fn refusal(
    code: Code,
    why: Why,
    wait: bool,
    off_kind: Option<i64>,
    held: &[permits::Stored],
    runs: &[Stored],
) -> model::Refusal {
    let permit = |id: i64| {
        held.iter()
            .find(|stored| stored.id == id)
            .map(permits::Stored::model)
    };
    let run = |id: &str| {
        runs.iter()
            .find(|stored| stored.id == id)
            .map(Stored::model)
    };
    let mut out = model::Refusal {
        code: refusal_code(code),
        reason: RefusalReason::LoadLimit,
        wait,
        off_kind: off_kind.and_then(permit),
        problem: None,
        clash: None,
        same_worktree: None,
        total: None,
        limit: None,
        busy_runs: None,
        busy_pids: None,
        window: None,
        next: None,
        in_permit: None,
        partner: None,
        until: None,
        short: None,
        short_count: None,
    };
    match why {
        Why::LightShape(problem) => {
            out.reason = RefusalReason::LightShape;
            out.problem = Some(problem);
        }
        Why::PairShape(problem) => {
            out.reason = RefusalReason::PairShape;
            out.problem = Some(problem);
        }
        Why::PairSoon { partner, from } => {
            out.reason = RefusalReason::PairSoon;
            out.partner = permit(partner);
            out.until = Some(DateTime::from_secs(from));
        }
        Why::LightClash {
            run: id,
            same_worktree,
        } => {
            out.reason = RefusalReason::LightClash;
            out.clash = run(&id);
            out.same_worktree = Some(same_worktree);
        }
        Why::RunsSpent { total, runs: max } => {
            out.reason = RefusalReason::RunsSpent;
            out.total = count(total);
            out.limit = limit(max);
        }
        Why::BusyKind { runs: ids, pids } => {
            out.reason = RefusalReason::BusyKind;
            out.busy_runs = Some(ids.iter().filter_map(|id| run(id)).collect());
            out.busy_pids = Some(pids);
        }
        Why::Per30Spent {
            window,
            per30,
            next_ms,
            in_permit,
        } => {
            out.reason = RefusalReason::Per30Spent;
            out.window = count(window);
            out.limit = limit(per30);
            out.next = next_ms.map(DateTime::from_millis);
            out.in_permit = Some(in_permit);
        }
        Why::LightLoad { partner } => {
            out.reason = RefusalReason::LightLoad;
            out.partner = permit(partner);
        }
        Why::LoadLimit => {}
        Why::LightPair { until } => {
            out.reason = RefusalReason::LightPair;
            out.until = Some(DateTime::from_secs(until));
        }
        Why::HeldOver {
            permit: before,
            until,
        } => {
            out.reason = RefusalReason::HeldOver;
            out.partner = permit(before);
            out.until = Some(DateTime::from_secs(until));
        }
        Why::NotShort(whys) => {
            out.reason = RefusalReason::NotShort;
            out.short_count = whys.iter().find_map(|why| match why {
                ShortWhy::Count(n) => count(*n),
                _ => None,
            });
            out.short = Some(
                whys.iter()
                    .map(|why| match why {
                        ShortWhy::Count(_) => model::ShortWhy::Count,
                        ShortWhy::Long => model::ShortWhy::Long,
                        ShortWhy::Unknown => model::ShortWhy::Unknown,
                        ShortWhy::Load => model::ShortWhy::Load,
                        ShortWhy::Render => model::ShortWhy::Render,
                    })
                    .collect(),
            );
        }
    }
    out
}

/// 判じに要る回を読む（古い順）: 流れている回（終わりの無い回は `running_max_minutes` の内だけ）・窓の内の回・
/// 効いている割り当ての内の回・同じ folder と型と指紋の回。
/// 要らない回が混ざってもよい（判じの側が選ぶ）。
async fn for_judging(
    tx: &mut sqlx::Transaction<'static, Sqlite>,
    now_ms: i64,
    asked: &Asked,
    lines: &Lines,
    operation: &str,
) -> Result<Vec<Stored>, Failure> {
    let window = i64::from(lines.short_window_minutes.max(lines.per30_minutes)) * 60_000;
    let rows = sqlx::query(concat!(
        "select ",
        columns!(),
        " from runs
          where (ended_ms is null and at_ms >= ?) or stuck = 1 or at_ms > ?
             or permit_id in (select id from permits where removed_at is null and until_at > ?)
             or (dir = ? and shape = ? and print = ?)
          order by at_ms, rowid"
    ))
    .bind(now_ms - i64::from(lines.running_max_minutes) * 60_000)
    .bind(now_ms - window)
    .bind(now_ms / 1000)
    .bind(&asked.dir)
    .bind(&asked.shape)
    .bind(&asked.print)
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    read_all(&rows, operation)
}

/// 始めたい回の、記す中身（判じに使わない欄も）。
struct Asked {
    id: String,
    key: String,
    project: String,
    role: Option<String>,
    /// 種の字（撮りは `shot`）。
    kind: String,
    command: String,
    worktree: String,
    real_worktree: String,
    repo: Option<String>,
    dir: String,
    shape: String,
    print: String,
    target: Option<String>,
    load1: f64,
    pid: Option<i64>,
    pid_started: Option<String>,
    gone: Vec<model::GoneRun>,
}

/// 判じる物: 手で流す命令の回か、撮りか。
enum Judged {
    Run(Begin),
    Shot(Shot),
}

/// 始めてよいかの答え（`BeginRun`・`BeginShot` の出力の中身）。
struct Begun {
    outcome: BeginOutcome,
    run: Option<model::Run>,
    permit: Option<model::Permit>,
    refusal: Option<model::Refusal>,
    replayed: bool,
    now: DateTime,
}

/// 入力の、どちらの操作にも在る欄を読む。
#[allow(clippy::too_many_arguments)]
fn common(
    id: &str,
    key: &str,
    project: &str,
    role: Option<&str>,
    command: &str,
    worktree: &str,
    load1: f64,
    pid: Option<i64>,
    pid_started: Option<&str>,
    gone: Option<Vec<model::GoneRun>>,
) -> Result<Asked, Failure> {
    let gone = gone.unwrap_or_default();
    for lost in &gone {
        run_id(&lost.id)?;
    }
    if gone.len() > LIST_MAX {
        return Err(Failure::invalid(format!(
            "processes・gone は {LIST_MAX} 個まで"
        )));
    }
    let worktree = line("worktree", worktree, false)?;
    Ok(Asked {
        id: run_id(id)?,
        key: one_line("key", key)?,
        project: one_line("project", project)?,
        role: role.map(|role| one_line("role", role)).transpose()?,
        kind: String::new(),
        command: line("command", command, false)?,
        real_worktree: worktree.clone(),
        worktree,
        repo: None,
        dir: ".".to_owned(),
        shape: String::new(),
        print: String::new(),
        target: None,
        load1: amount("load1", load1)?,
        pid,
        pid_started: pid_started
            .map(|text| one_line("pidStarted", text))
            .transpose()?,
        gone,
    })
}

/// host が「居ない」と確かめた回を片付ける: 終わりの無い回は終わった回にし、止めきれなかった process の印が残る回は、
/// その印を外す。記録の pid・その始まった時刻が、host の見た物と合う回だけ（古い一覧や pid の使い回しで、別の回を閉じない）。
/// 終わった回にした id と、印を外した id を返す（並べられた順）。
async fn clear_gone(
    tx: &mut sqlx::Transaction<'static, Sqlite>,
    now_ms: i64,
    by: &str,
    gone: &[model::GoneRun],
    op: &str,
) -> Result<(Vec<String>, Vec<String>), Failure> {
    let mut ended = Vec::new();
    let mut cleared = Vec::new();
    for lost in gone {
        let closed = sqlx::query(
            "update runs set ended_ms = ?, ended_how = 'gone', ended_by = ?
             where id = ? and ended_ms is null
               and (pid is null or pid = ?) and (pid_started is null or pid_started = ?)",
        )
        .bind(now_ms)
        .bind(by)
        .bind(&lost.id)
        .bind(lost.pid)
        .bind(&lost.pid_started)
        .execute(&mut **tx)
        .await
        .map_err(|e| Failure::db(op, e))?;
        if closed.rows_affected() > 0 {
            ended.push(lost.id.clone());
        }
        let unstuck = sqlx::query(
            "update runs set stuck = 0
             where id = ? and stuck = 1 and ended_how = 'end'
               and (pid is null or pid = ?) and (pid_started is null or pid_started = ?)",
        )
        .bind(&lost.id)
        .bind(lost.pid)
        .bind(&lost.pid_started)
        .execute(&mut **tx)
        .await
        .map_err(|e| Failure::db(op, e))?;
        if unstuck.rows_affected() > 0 {
            cleared.push(lost.id.clone());
        }
    }
    Ok((ended, cleared))
}

/// 回を始めてよいかを判じ、よければ始まりを記す（`BeginRun`・`BeginShot` の中身）。
async fn begin(
    db: &Db,
    op: &'static str,
    lines: &Lines,
    by: &str,
    asked: Asked,
    judged: &Judged,
) -> Result<Begun, Failure> {
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(op, e))?;
    mode::ensure_service(&mut tx, op).await?;
    // 今は、書く接続を取った後に読む（待っている間に進んだ時刻で判じない）。
    let now_ms = db::now_millis();
    let now = DateTime::from_millis(now_ms);
    let held = permits::live(&mut *tx, now_ms / 1000, op).await?;

    // 同じ id の送り直しは、前に記した回を返す（2 度は数えない）。線の値の照らしより先に見る
    // （記した後に覚えた組が替わっても、送り直しは前の回を受け取れる）。
    if let Some(stored) = find(&mut *tx, &asked.id, op).await? {
        if stored.key != asked.key {
            return Err(Failure::invalid("id は、ほかの Key の回で使われている"));
        }
        tx.commit().await.map_err(|e| Failure::db(op, e))?;
        return Ok(Begun {
            outcome: BeginOutcome::Go,
            permit: held
                .iter()
                .find(|permit| Some(permit.id) == stored.permit_id)
                .map(permits::Stored::model),
            run: Some(stored.model()),
            refusal: None,
            replayed: true,
            now,
        });
    }

    lines::agree(&mut tx, lines, by, op).await?;

    // host が「居ない」と確かめた回を、判じの前に片付ける。
    clear_gone(&mut tx, now_ms, by, &asked.gone, op).await?;

    notices::sweep(&mut tx, now_ms, lines, op).await?;
    // 判じには、空けていない割り当て（いつまでを過ぎても、流れている回が在る物も）を渡す。
    let held = permits::holding(&mut tx, now_ms, Some(lines), op).await?;
    let slots: Vec<_> = held.iter().map(permits::Stored::held).collect();
    let runs = for_judging(&mut tx, now_ms, &asked, lines, op).await?;
    let past: Vec<Past> = runs.iter().map(Stored::past).collect();
    let verdict = match judged {
        Judged::Run(begin) => decide(now_ms, &slots, &past, begin, lines),
        Judged::Shot(shot) => decide_shot(now_ms, &slots, &past, shot, lines),
    };
    let model_of = |id: Option<i64>| {
        held.iter()
            .find(|stored| Some(stored.id) == id)
            .map(permits::Stored::model)
    };
    let output = match verdict {
        Verdict::Go {
            mode,
            permit,
            light,
            shaped,
            cap,
        } => {
            let stored = Stored {
                id: asked.id,
                key: asked.key,
                project: asked.project,
                role: asked.role,
                kind: asked.kind,
                mode,
                at_ms: now_ms,
                permit_id: permit,
                permit_from: held
                    .iter()
                    .find(|stored| Some(stored.id) == permit)
                    .map(permits::Stored::starts),
                light,
                worktree: asked.worktree,
                real_worktree: asked.real_worktree,
                repo: asked.repo,
                dir: asked.dir,
                shape: asked.shape,
                print: asked.print,
                target: asked.target,
                shaped,
                cap_secs: cap,
                load_max: Some(asked.load1),
                command: asked.command,
                load1: asked.load1,
                pid: asked.pid,
                pid_started: asked.pid_started,
                idle: false,
                beat_ms: None,
                unknown_ms: None,
                ended_ms: None,
                gone: false,
                seconds: None,
                status: None,
                signal: None,
                stopped: None,
                stuck: false,
                built: None,
            };
            sqlx::query(
                "insert into runs (id, key, project, role, kind, mode, at_ms, permit_id, light, worktree,
                   real_worktree, repo, dir, shape, print, target, command, load1, pid, pid_started,
                   shaped, cap_secs, load_max, created_at, created_by)
                 values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&stored.id)
            .bind(&stored.key)
            .bind(&stored.project)
            .bind(&stored.role)
            .bind(&stored.kind)
            .bind(stored.mode.as_str())
            .bind(stored.at_ms)
            .bind(stored.permit_id)
            .bind(stored.light)
            .bind(&stored.worktree)
            .bind(&stored.real_worktree)
            .bind(&stored.repo)
            .bind(&stored.dir)
            .bind(&stored.shape)
            .bind(&stored.print)
            .bind(&stored.target)
            .bind(&stored.command)
            .bind(stored.load1)
            .bind(stored.pid)
            .bind(&stored.pid_started)
            .bind(stored.shaped)
            .bind(stored.cap_secs)
            .bind(stored.load_max)
            .bind(db::now())
            .bind(by)
            .execute(&mut *tx)
            .await
            .map_err(|e| Failure::db(op, e))?;
            tracing::info!(
                id = stored.id,
                key = stored.key,
                kind = stored.kind,
                mode = stored.mode.as_str(),
                permit,
                by,
                "回を始めた"
            );
            Begun {
                outcome: BeginOutcome::Go,
                permit: model_of(permit),
                run: Some(stored.model()),
                refusal: None,
                replayed: false,
                now,
            }
        }
        Verdict::No {
            code,
            why,
            wait,
            off_kind,
        } => {
            // 断りの字に要るので、判じに使った自分の割り当ても返す（芯と同じ引き方）。
            let kind = match judged {
                Judged::Run(begin) => Some(begin.kind),
                Judged::Shot(_) => None,
            };
            let own = own_permit(now_ms, &slots, &asked.key, kind)
                .0
                .map(|slot| slot.id);
            Begun {
                outcome: BeginOutcome::No,
                run: None,
                permit: model_of(own),
                refusal: Some(refusal(code, why, wait, off_kind, &held, &runs)),
                replayed: false,
                now,
            }
        }
    };
    // 始めなかった時も commit する（線の値の組の覚え・居ないと確かめた回の終わり・控えた知らせを残すため）。
    tx.commit().await.map_err(|e| Failure::db(op, e))?;
    Ok(output)
}

pub async fn begin_run(db: Arc<Db>, input: BeginRunInput) -> Result<BeginRunOutput, BeginRunError> {
    let lines = lines::from_model(&input.lines)?;
    let by = one_line("by", &input.by)?;
    let processes = input.processes.unwrap_or_default();
    if processes.len() > LIST_MAX {
        return Err(Failure::invalid(format!("processes・gone は {LIST_MAX} 個まで")).into());
    }
    let mut asked = common(
        &input.id,
        &input.key,
        &input.project,
        input.role.as_deref(),
        &input.command,
        &input.worktree,
        input.load1,
        input.pid,
        input.pid_started.as_deref(),
        input.gone,
    )?;
    let kind = kind_core(&input.kind);
    if kind == Kind::Shot {
        // 撮りは BeginShot で判じる（撮りの決まり: 軽い割り当ての内は 2 つの割り当てを通じて 1 つ・重なる間の load）。
        return Err(Failure::invalid(
            "kind に shot は書けない（撮りは BeginShot で始める）".to_owned(),
        )
        .into());
    }
    asked.kind = kind.as_str().to_owned();
    if let Some(real) = input.real_worktree.as_deref() {
        asked.real_worktree = line("realWorktree", real, false)?;
    }
    asked.repo = optional("repo", input.repo.as_deref())?;
    asked.dir = line("dir", &input.dir, false)?;
    asked.shape = line("shape", &input.shape, false)?;
    asked.print = line("print", &input.print, true)?;
    asked.target = optional("target", input.target.as_deref())?;
    let judged = Judged::Run(Begin {
        key: asked.key.clone(),
        kind,
        worktree: asked.worktree.clone(),
        real_worktree: asked.real_worktree.clone(),
        repo: asked.repo.clone(),
        dir: asked.dir.clone(),
        shape: asked.shape.clone(),
        print: asked.print.clone(),
        load1: asked.load1,
        fresh: input.fresh.unwrap_or(false),
        carry: input.carry.unwrap_or(false),
        light_problem: optional("lightProblem", input.light_problem.as_deref())?,
        light_read: input.light_read.unwrap_or(false),
        target: asked.target.clone(),
        render: input.render.unwrap_or(false),
        processes: processes
            .into_iter()
            .map(|process| Proc {
                pid: process.pid,
                run: process.run,
            })
            .collect(),
    });
    let begun = begin(&db, "BeginRun", &lines, &by, asked, &judged).await?;
    Ok(BeginRunOutput {
        outcome: begun.outcome,
        run: begun.run,
        permit: begun.permit,
        refusal: begun.refusal,
        replayed: begun.replayed,
        now: begun.now,
    })
}

pub async fn begin_shot(
    db: Arc<Db>,
    input: BeginShotInput,
) -> Result<BeginShotOutput, BeginShotError> {
    let lines = lines::from_model(&input.lines)?;
    let by = one_line("by", &input.by)?;
    let mut asked = common(
        &input.id,
        &input.key,
        &input.project,
        input.role.as_deref(),
        &input.command,
        &input.worktree,
        input.load1,
        input.pid,
        input.pid_started.as_deref(),
        input.gone,
    )?;
    SHOT.clone_into(&mut asked.kind);
    asked.shape = line("shape", &input.shape, false)?;
    let judged = Judged::Shot(Shot {
        key: asked.key.clone(),
        load1: asked.load1,
        light_problem: optional("lightProblem", input.light_problem.as_deref())?,
    });
    let begun = begin(&db, "BeginShot", &lines, &by, asked, &judged).await?;
    Ok(BeginShotOutput {
        outcome: begun.outcome,
        run: begun.run,
        permit: begun.permit,
        refusal: begun.refusal,
        replayed: begun.replayed,
        now: begun.now,
    })
}

pub async fn beat_run(db: Arc<Db>, input: BeatRunInput) -> Result<BeatRunOutput, BeatRunError> {
    const OP: &str = "BeatRun";
    let id = run_id(&input.id)?;
    let load1 = input
        .load1
        .map(|value| amount("load1", value))
        .transpose()?;
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    let now_ms = db::now_millis();
    let row = sqlx::query(concat!(
        "update runs set beat_ms = ?, unknown_ms = null, idle = coalesce(?, idle),
           load_max = case when ? is null then load_max else max(coalesce(load_max, load1), ?) end
         where id = ? and ended_ms is null returning ",
        columns!()
    ))
    .bind(now_ms)
    .bind(input.idle)
    .bind(load1)
    .bind(load1)
    .bind(&id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    let stored = row
        .as_ref()
        .map(Stored::read)
        .transpose()
        .map_err(|e| Failure::db(OP, e))?;
    // 重ねてよい割り当て（軽い・名指し）が重なる間の load の線。線の値は、覚えた組を使う（心拍は組を運ばない）。
    // 回の割り当ては、消した物・過ぎた物も読む（回が流れている間は、始めた時の割り当てで見続ける）。
    // 重ねてよい割り当てかは light_stop が見る（名指しの割り当ての回も、後から始まった側なら止める。local-91 の C）。
    let mut partner = None;
    if let (Some(stored), Some(load1)) = (&stored, load1)
        && let Some(own) = stored.permit_id
        && let Some(lines) = lines::stored(&mut *tx, OP).await?
        && let Some(own) = permits::find(&mut *tx, own, OP).await?
    {
        let held = permits::holding(&mut tx, now_ms, Some(&lines), OP).await?;
        let slots: Vec<_> = held.iter().map(permits::Stored::held).collect();
        partner = light_stop(now_ms, &own.held(), &slots, load1, &lines).and_then(|id| {
            held.iter()
                .find(|permit| permit.id == id)
                .map(permits::Stored::model)
        });
    }
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    Ok(BeatRunOutput {
        known: stored.is_some(),
        stop: partner.is_some(),
        partner,
        now: DateTime::from_millis(now_ms),
    })
}

pub async fn report_gone(
    db: Arc<Db>,
    input: ReportGoneInput,
) -> Result<ReportGoneOutput, ReportGoneError> {
    const OP: &str = "ReportGone";
    let by = one_line("by", &input.by)?;
    if input.gone.is_empty() || input.gone.len() > LIST_MAX {
        return Err(Failure::invalid(format!("gone は 1 個から {LIST_MAX} 個まで")).into());
    }
    for lost in &input.gone {
        run_id(&lost.id)?;
    }
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    // 今は、書く接続を取った後に読む（待っている間に進んだ時刻で終わりを記さない）。
    let now_ms = db::now_millis();
    let (ended, cleared) = clear_gone(&mut tx, now_ms, &by, &input.gone, OP).await?;
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    Ok(ReportGoneOutput {
        ended,
        cleared,
        now: DateTime::from_millis(now_ms),
    })
}

pub async fn end_run(db: Arc<Db>, input: EndRunInput) -> Result<EndRunOutput, EndRunError> {
    const OP: &str = "EndRun";
    let id = run_id(&input.id)?;
    let by = one_line("by", &input.by)?;
    let seconds = amount("seconds", input.seconds)?;
    let built = input
        .built
        .map(|value| amount("built", value))
        .transpose()?;
    let signal = input
        .signal
        .as_deref()
        .map(|text| one_line("signal", text))
        .transpose()?;
    let stopped = optional("stopped", input.stopped.as_deref())?;
    let stuck = input.stuck.unwrap_or(false);

    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    mode::ensure_service(&mut tx, OP).await?;
    let now_ms = db::now_millis();
    // 終わった時刻: 呼ぶ側が添えた時刻（遅れて届いた終わり）。今より後なら今、回の始まりより前なら始まりにする。
    let ended_ms = input
        .ended
        .and_then(|at| at.to_millis().ok())
        .map_or(now_ms, |at| at.min(now_ms));
    let row = sqlx::query(concat!(
        "update runs set ended_ms = max(?, at_ms), ended_how = 'end', seconds = ?, status = ?,
           signal = ?, stopped = ?, stuck = ?, built = ?, ended_by = ?
         where id = ? and ended_ms is null returning ",
        columns!()
    ))
    .bind(ended_ms)
    .bind(seconds)
    .bind(input.status)
    .bind(&signal)
    .bind(&stopped)
    .bind(stuck)
    .bind(built)
    .bind(&by)
    .bind(&id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| Failure::db(OP, e))?;
    let ended = row
        .as_ref()
        .map(Stored::read)
        .transpose()
        .map_err(|e| Failure::db(OP, e))?;
    let (ended, run) = match ended {
        Some(stored) => {
            tracing::info!(
                id,
                seconds,
                status = input.status,
                stuck,
                by,
                "回が終わった"
            );
            (true, Some(stored))
        }
        None => {
            // もう終わった回。止めきれなかった process が居なくなった知らせだけは受ける。
            let mut found = find(&mut *tx, &id, OP).await?;
            if let Some(stored) = &mut found
                && stored.stuck
                && input.stuck == Some(false)
            {
                sqlx::query("update runs set stuck = 0 where id = ?")
                    .bind(&id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| Failure::db(OP, e))?;
                stored.stuck = false;
                tracing::info!(id, by, "止めきれなかった process が居なくなった");
            }
            (false, found)
        }
    };
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    Ok(EndRunOutput {
        ended,
        run: run.as_ref().map(Stored::model),
        now: DateTime::from_millis(now_ms),
    })
}

/// 流れている回（と、止めきれなかった process が残る回）を、API の形で読む。
pub(crate) async fn running(
    conn: &mut SqliteConnection,
    now_ms: i64,
    lines: Option<&Lines>,
    operation: &str,
) -> Result<Vec<model::Run>, Failure> {
    let rows = sqlx::query(concat!(
        "select ",
        columns!(),
        " from runs where ended_ms is null or stuck = 1 order by at_ms, rowid"
    ))
    .fetch_all(conn)
    .await
    .map_err(|e| Failure::db(operation, e))?;
    Ok(read_all(&rows, operation)?
        .iter()
        // 線の値をまだ覚えていなければ、長さでは落とさない。
        .filter(|stored| lines.is_none_or(|lines| stored.past().running(now_ms, lines)))
        .map(Stored::model)
        .collect())
}

pub async fn list_runs(
    db: Arc<Db>,
    _input: ListRunsInput,
) -> Result<ListRunsOutput, ListRunsError> {
    const OP: &str = "ListRuns";
    let now_ms = db::now_millis();
    let mut conn = db.read().acquire().await.map_err(|e| Failure::db(OP, e))?;
    let lines = lines::stored(&mut *conn, OP).await?;
    Ok(ListRunsOutput {
        runs: running(&mut conn, now_ms, lines.as_ref(), OP).await?,
        now: DateTime::from_millis(now_ms),
    })
}
