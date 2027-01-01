//! 回（CPU 負荷の高い命令 1 度の流し）を始めてよいかの判じ。
//!
//! 今の roster の判じ（`heavy run`）と同じ順・同じ結果にする:
//! 1. 自分の割り当て（始まっていて、いつまでが今より後）を引く。種の欄が在り、命令の種が外なら、割り当てが無いものとして判じる。
//! 2. 軽い割り当ての内（と、名指しの割り当てが重なる間）: 形が外れれば流さない。重なる相手の割り当ての回と、同じ worktree か出力先なら流さない。
//! 3. 割り当ての回数を使い切っていれば流さない。
//! 4. ほかの同じ種が、手で流す本数の線以上に流れていれば待たせる。
//! 5. 割り当ての内: 30 分の回数・軽い割り当てが重なる間の load・load の線を見る。
//! 6. 割り当ての外: 軽い割り当てが 2 つ重なる間は流さない。短い物の線（30 分の回数・前の回の長さ・load）を見る。
//!
//! host でしか分からない事は、呼ぶ側が読んで渡す: load・ps に見えた同じ種の process と、それがどの回の子孫か・
//! 作り物が無い初回か・軽い割り当ての形・worktree の実の path・組み終えた cargo run か（心拍）・
//! 終わりの知らせ無しに居なくなった回。待てる断りで、いつまで待つかも、呼ぶ側が決める。
//! 時刻は Unix のミリ秒。割り当ての始まり・いつまでは秒。
//!
//! 共有の口を開く撮り（種の字 `shot`）は、別の判じ（[`decide_shot`]）: 長さの覚え・同じ種の本数・割り当ての回数は見ず、
//! 割り当ての外では短い物の数と load、軽い割り当ての内では「撮りは同時に 1 つ」と重なる間の load を見る。
use crate::lines::Lines;
use crate::permit::Kind;

/// 回の流し方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 割り当ての内。
    Permit,
    /// 割り当ての外の短い物。
    Short,
    /// 素で打つ印の割り当てで、守りが通した回。
    Raw,
    /// push の確かめ。
    Push,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Permit => "permit",
            Mode::Short => "short",
            Mode::Raw => "raw",
            Mode::Push => "push",
        }
    }

    pub fn parse(text: &str) -> Option<Mode> {
        [Mode::Permit, Mode::Short, Mode::Raw, Mode::Push]
            .into_iter()
            .find(|mode| mode.as_str() == text)
    }
}

/// 判じに使う、効いている割り当て。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub id: i64,
    pub key: String,
    /// 始まり（Unix の秒）。
    pub from: i64,
    /// いつまで（Unix の秒）。
    pub until: i64,
    pub light: bool,
    /// 名指しの割り当て（重なる間は軽い形で流す条件で、重ねてよいと名指した割り当て。local-91 の C）。
    pub pair: bool,
    /// 種。空なら、種を絞らない。
    pub kinds: Vec<Kind>,
    pub runs: Option<i64>,
    pub per30: Option<i64>,
    /// いつまでの後も、流れている回が在るので空けない時刻（[`held_until`]）。
    pub held_until: Option<i64>,
}

impl Held {
    /// 重ねてよい割り当てか（軽い割り当てか名指しの割り当て）。
    pub fn joinable(&self) -> bool {
        self.light || self.pair
    }

    /// 始まっていて、いつまでが今より後か（新しく回を始めてよい間）。
    fn open(&self, now_ms: i64) -> bool {
        self.from * 1000 <= now_ms && self.until * 1000 > now_ms
    }

    /// 空ける時刻: いつまでと、空けない時刻の遅い方。
    fn end(&self) -> i64 {
        self.held_until
            .map_or(self.until, |held| held.max(self.until))
    }

    /// 始まっていて、まだ空けていないか（いつまでを過ぎても、流れている回が在る間は空けない）。
    /// ほかの Key の割り当てを、重なる相手として見る時に使う。
    fn occupying(&self, now_ms: i64) -> bool {
        self.from * 1000 <= now_ms && self.end() * 1000 > now_ms
    }

    /// いつまでを過ぎたが、流れている回が在るので空けていないか。
    fn held_over(&self, now_ms: i64) -> bool {
        self.until * 1000 <= now_ms && self.occupying(now_ms)
    }
}

/// 回の終わり。
#[derive(Clone, Debug, PartialEq)]
pub struct Ended {
    /// 長さ（秒）。
    pub seconds: f64,
    /// 0 で終わったか。
    pub zero: bool,
    /// 命令が止めた回（長さの上限・load の線）。
    pub stopped: bool,
    /// 止めきれなかった process が、まだ居る。
    pub stuck: bool,
    /// cargo run の、組んだ binary が起きるまでの秒。
    pub built: Option<f64>,
}

impl Ended {
    /// 長さの覚えに使う長さと、0 で終わった回と見るか。止めた回・止めきれなかった回は、0 で終わっていても見ない。
    /// 組んだ binary が起きた回は、終わり方を問わず組めた回と見る。
    fn length(&self) -> (f64, bool) {
        if self.stopped || self.stuck {
            return (self.seconds, false);
        }
        match self.built {
            Some(built) => (built, true),
            None => (self.seconds, self.zero),
        }
    }
}

/// 前の回（流れている回も）。
#[derive(Clone, Debug, PartialEq)]
pub struct Past {
    pub id: String,
    pub key: String,
    /// 種の字（`cargo` など。撮りは `shot`）。
    pub kind: String,
    pub mode: Mode,
    /// 始めた時刻（Unix のミリ秒）。
    pub at_ms: i64,
    /// 割り当ての内の回なら、その割り当ての番号。
    pub permit: Option<i64>,
    pub light: bool,
    /// 字のままの path（長さの覚えの鍵）。
    pub worktree: String,
    /// 実の path（symlink を解いた物。重なる相手の回と同じ worktree かの照らし）。
    pub real_worktree: String,
    pub repo: Option<String>,
    pub dir: String,
    pub shape: String,
    pub print: String,
    /// 軽い cargo の出力先。
    pub target: Option<String>,
    /// 軽い形で流した回（host が形を読み、軽い形だった。local-91 の C）。
    pub shaped: bool,
    /// この回の長さの上限（秒）を、始める時に決めた物（名指しの割り当ての回。無ければ [`cap_secs`] の既定）。
    pub cap: Option<i64>,
    /// 組み終えて binary を流しているだけの cargo run（host が知らせる）。
    pub idle: bool,
    pub end: Option<Ended>,
}

impl Past {
    /// 流れているか: 止めきれなかった回は、残りが居る間。ほかは、終わりが無く、素の回でなく、
    /// 始まりから `running_max_minutes` の内。
    pub fn running(&self, now_ms: i64, lines: &Lines) -> bool {
        match &self.end {
            Some(end) => end.stuck,
            None => {
                self.mode != Mode::Raw
                    && now_ms - self.at_ms <= i64::from(lines.running_max_minutes) * 60_000
            }
        }
    }

    fn own_key(&self) -> (&str, &str, &str, &str) {
        (&self.worktree, &self.dir, &self.shape, &self.print)
    }

    fn repo_key(&self) -> (&str, &str, &str, &str) {
        (
            self.repo.as_deref().unwrap_or(&self.worktree),
            &self.dir,
            &self.shape,
            &self.print,
        )
    }

    /// 長さの覚えに使わない回（素の回・push の確かめ・撮り。撮りの判じは長さを見ないので、覚えにも入れない）。
    fn not_remembered(&self) -> bool {
        matches!(self.mode, Mode::Raw | Mode::Push) || self.kind == SHOT
    }
}

/// host の ps に見えた、ほかの同じ種の process（根）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: i64,
    /// 記録の流れている回の子孫なら、その回の id。
    pub run: Option<String>,
}

/// 始めたい回。
#[derive(Clone, Debug, PartialEq)]
pub struct Begin {
    pub key: String,
    pub kind: Kind,
    /// 字のままの path（長さの覚えの鍵）。
    pub worktree: String,
    /// 実の path（symlink を解いた物）。
    pub real_worktree: String,
    pub repo: Option<String>,
    pub dir: String,
    pub shape: String,
    pub print: String,
    /// host で読んだ 1 分の load。
    pub load1: f64,
    /// 作り物が無い初回（target が空・node_modules が無い）。
    pub fresh: bool,
    /// 同じ repo のほかの worktree から、長さの覚えを引き継いでよい形か。
    pub carry: bool,
    /// 軽い割り当てで流せない形なら、その訳（host が命令の形と cargo の設定を読んで決める）。
    pub light_problem: Option<String>,
    /// host が軽い形かを読んだか（読んで `light_problem` が無ければ、軽い形の回。local-91 の C）。
    pub light_read: bool,
    /// 軽い cargo の出力先。
    pub target: Option<String>,
    /// Blender の render。
    pub render: bool,
    /// host の ps に見えた、ほかの同じ種の process（cargo・vitest だけ）。
    pub processes: Vec<Proc>,
}

/// 断りの重さ（今の `heavy run` の終了コードと同じ分け）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// 待てば流れる（75）。
    Busy,
    /// この割り当てでは流せない（76）。
    Spent,
    /// 割り当てが無く、短い物でもない（77）。
    NoPermit,
}

/// 短い物として流せない訳。
#[derive(Clone, Debug, PartialEq)]
pub enum ShortWhy {
    /// 窓の内の回数が上限以上。
    Count(usize),
    /// 前に、短い物の長さ以上かかった回が在る。
    Long,
    /// 前の回の長さを知らない（初回・落ちた回だけ）。
    Unknown,
    /// load が短い物の線以上。
    Load,
    /// Blender の render。
    Render,
}

/// 断りの訳。
#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    /// 軽い割り当てで流せない形。
    LightShape(String),
    /// 名指しの割り当てが重なる間は、軽い形の外を流さない（形の訳か、形を読めていない訳）。
    PairShape(String),
    /// 名指しの割り当てで軽い形の外の回を始めるには、重なる相手（`partner`）の始まり（`from`。秒）まで 1 分も無い。
    PairSoon { partner: i64, from: i64 },
    /// 重なる軽い割り当ての回（`run`）が、同じ worktree か出力先を使った。
    LightClash { run: String, same_worktree: bool },
    /// 割り当ての回数を使い切った。
    RunsSpent { total: usize, runs: i64 },
    /// ほかの同じ種が流れている。`runs` は記録の回、`pids` は ps の process。
    BusyKind { runs: Vec<String>, pids: Vec<i64> },
    /// 30 分の回数（か回数）を使い切った。`next_ms` は次に流せる時刻、`in_permit` はそれが割り当ての内か。
    Per30Spent {
        window: usize,
        per30: i64,
        next_ms: Option<i64>,
        in_permit: bool,
    },
    /// 軽い割り当てが重なっていて、load が線以上。
    LightLoad { partner: i64 },
    /// load が線以上（割り当ての内でも始めない）。
    LoadLimit,
    /// 軽い割り当てが 2 つ重なっている間は、割り当ての外の短い物を流さない。`until` は重なりが終わる時刻（秒）。
    LightPair { until: i64 },
    /// 前の割り当て（別の Key）が、いつまでを過ぎても流れている回が在るので、まだ空いていない。
    /// `until` は、その割り当てを空ける時刻（秒。回が終われば、もっと早く空く）。
    HeldOver { permit: i64, until: i64 },
    /// 割り当ての外で、短い物として流せない。
    NotShort(Vec<ShortWhy>),
}

/// 判じの結果。
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// 始めてよい。`permit` は割り当ての内ならその番号。`shaped` は軽い形の回か、`cap` は回の長さの上限（秒）を
    /// 始める時に決めた物（名指しの割り当ての回。無ければ [`cap_secs`] の既定）。
    Go {
        mode: Mode,
        permit: Option<i64>,
        light: bool,
        shaped: bool,
        cap: Option<i64>,
    },
    /// 始めない。`wait` は、呼ぶ側が見直しながら待ってよい断りか（ほかの同じ種・重なる間の load）。
    /// `off_kind` は、種の合わない自分の割り当ての番号。
    No {
        code: Code,
        why: Why,
        wait: bool,
        off_kind: Option<i64>,
    },
}

/// 割り当て `permit` の内の回の数え。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Use {
    /// 割り当ての内の回（落ちた回・打ち直し・素の回も数える。push の確かめ・短い物・撮りは数えない）。
    pub total: usize,
    /// 窓（`per30_minutes`）の内の回。
    pub window: usize,
    /// 30 分の回数を使い切った時に、次に流せる時刻（ミリ秒）。
    pub next_ms: Option<i64>,
}

/// 割り当ての内の回を数える。
pub fn permit_use(runs: &[Past], permit: &Held, now_ms: i64, lines: &Lines) -> Use {
    let window_ms = i64::from(lines.per30_minutes) * 60_000;
    let mine = runs.iter().filter(|run| {
        run.permit == Some(permit.id)
            && matches!(run.mode, Mode::Permit | Mode::Raw)
            && Kind::parse(&run.kind).is_some_and(Kind::counts_runs)
    });
    let mut total = 0;
    let mut recent: Vec<i64> = Vec::new();
    for run in mine {
        total += 1;
        if run.at_ms > now_ms - window_ms {
            recent.push(run.at_ms);
        }
    }
    recent.sort_unstable();
    let next_ms = permit
        .per30
        .and_then(|per30| usize::try_from(per30).ok())
        .filter(|per30| *per30 >= 1 && recent.len() >= *per30)
        .map(|per30| recent[recent.len() - per30] + window_ms);
    Use {
        total,
        window: recent.len(),
        next_ms,
    }
}

/// 窓（`short_window_minutes`）の内に、`key` が割り当ての外で流した短い物の数（種を合わせて。撮りも）。
pub fn short_count(runs: &[Past], key: &str, now_ms: i64, lines: &Lines) -> usize {
    let edge = now_ms - i64::from(lines.short_window_minutes) * 60_000;
    runs.iter()
        .filter(|run| run.key == key && run.mode == Mode::Short && run.at_ms > edge)
        .count()
}

/// 前の回の長さの覚え。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Length {
    /// 短い物の長さ以上かかった回が在る。
    Long,
    /// いちばん新しい、0 で終わった回の秒。
    Seconds(f64),
    /// 覚えが無い。
    None,
}

/// 同じ worktree・folder・型・指紋の、前の回の長さ。`runs` は古い順。
fn last_length(runs: &[Past], begin: &Begin, lines: &Lines) -> Length {
    let key = (
        begin.worktree.as_str(),
        begin.dir.as_str(),
        begin.shape.as_str(),
        begin.print.as_str(),
    );
    let mut latest = Length::None;
    for run in runs {
        if run.not_remembered() || run.own_key() != key {
            continue;
        }
        let Some(end) = &run.end else { continue };
        let (seconds, ok) = end.length();
        if seconds >= f64::from(lines.short_seconds) {
            return Length::Long;
        }
        if ok {
            latest = Length::Seconds(seconds);
        }
    }
    latest
}

/// 同じ repo のほかの worktree から引き継ぐ長さ: いちばん新しい、0 で終わった短い回の秒。長い回は見ない。
fn carried_length(runs: &[Past], begin: &Begin, lines: &Lines) -> Length {
    let key = (
        begin.repo.as_deref().unwrap_or(&begin.worktree),
        begin.dir.as_str(),
        begin.shape.as_str(),
        begin.print.as_str(),
    );
    let mut latest: Option<(i64, f64)> = None;
    for run in runs {
        if run.not_remembered() || run.repo_key() != key {
            continue;
        }
        let Some(end) = &run.end else { continue };
        let (seconds, ok) = end.length();
        if !ok || seconds >= f64::from(lines.short_seconds) {
            continue;
        }
        if latest.is_none_or(|(at, _)| run.at_ms > at) {
            latest = Some((run.at_ms, seconds));
        }
    }
    latest.map_or(Length::None, |(_, seconds)| Length::Seconds(seconds))
}

/// `key` の、始まっていて、いつまでが今より後の割り当て（いちばん早く始まった物）を、判じに使う割り当てと、
/// 種の合わない割り当てに分けて返す。`kind` が在り、割り当ての種の欄がそれを含まなければ、種の合わない割り当て
/// （割り当てが無いものとして判じる）。`kind` が無ければ（撮り）、種の欄は見ない。
pub fn own_permit<'a>(
    now_ms: i64,
    permits: &'a [Held],
    key: &str,
    kind: Option<Kind>,
) -> (Option<&'a Held>, Option<&'a Held>) {
    let held = permits
        .iter()
        .find(|permit| permit.key == key && permit.open(now_ms));
    let fits = |permit: &&Held| {
        kind.is_none_or(|kind| permit.kinds.is_empty() || permit.kinds.contains(&kind))
    };
    match held {
        Some(permit) if fits(&permit) => (Some(permit), None),
        other => (None, other),
    }
}
/// 重ねてよい割り当て `slot` と今重なっている相手: 別の Key の、始まって空けていない重ねてよい割り当て。
fn light_partner<'a>(now_ms: i64, permits: &'a [Held], slot: Option<&Held>) -> Option<&'a Held> {
    slot.filter(|permit| permit.joinable()).and_then(|own| {
        permits
            .iter()
            .find(|permit| permit.joinable() && permit.key != own.key && permit.occupying(now_ms))
    })
}
/// 名指しの割り当て `own` の後に重なる相手: 別の Key の、まだ始まっていない重ねてよい割り当てのうち、いちばん早く始まる物。
fn next_partner<'a>(now_ms: i64, permits: &'a [Held], own: &Held) -> Option<&'a Held> {
    permits
        .iter()
        .filter(|permit| permit.joinable() && permit.key != own.key && permit.from * 1000 > now_ms)
        .min_by_key(|permit| permit.from)
}
/// 前の割り当て（別の Key）が、いつまでを過ぎても空いていなければ、その訳。重ねてよい割り当てどうしは除く
/// （重なる相手として、別に見る）。ただし、前の割り当ての内で軽い形の外の回が流れていれば、重ねてよいどうしでも待たせる
/// （名指しの割り当てのいつまでちょうどから置いた相手を、縛りの無い回の隣で流さない。local-91 の review-11 の 1）。
fn held_over_before(
    now_ms: i64,
    permits: &[Held],
    runs: &[Past],
    slot: Option<&Held>,
    lines: &Lines,
) -> Option<Why> {
    let own = slot?;
    let unshaped = |permit: &Held| {
        runs.iter().any(|run| {
            run.permit == Some(permit.id) && !run.light && !run.shaped && run.running(now_ms, lines)
        })
    };
    permits
        .iter()
        .find(|permit| {
            permit.key != own.key
                && permit.held_over(now_ms)
                && (!(own.joinable() && permit.joinable()) || unshaped(permit))
        })
        .map(|before| Why::HeldOver {
            permit: before.id,
            until: before.end(),
        })
}
/// 重ねてよい割り当てが、重ねてよい数（`light_max`）だけ重なっていれば、その訳（割り当ての外の短い物・撮りを流さない）。
fn light_pair(now_ms: i64, permits: &[Held], lines: &Lines) -> Option<Why> {
    let mut until: Vec<i64> = permits
        .iter()
        .filter(|permit| permit.joinable() && permit.occupying(now_ms))
        .map(Held::end)
        .collect();
    if until.len() < lines.light_max as usize {
        return None;
    }
    until.sort_unstable();
    Some(Why::LightPair { until: until[0] })
}
/// Chrome を起こす回（撮りと playwright）のうち、`kinds` の種で流れている物の初めの 1 つ。撮りと playwright は、
/// どちらも Chrome を起こし GPU は load に出ないので、種をまたいで「Chrome は同時に 1 つ」に数える（撮りは軽い割り当てか
/// に依らず、どの割り当ての内でも流せるので、割り当ての組（[`crate::permit`] の `chrome_clash`）だけでは重なりを防げない）。
fn chrome_running<'a>(
    now_ms: i64,
    runs: &'a [Past],
    kinds: &[&str],
    lines: &Lines,
) -> Option<&'a Past> {
    runs.iter()
        .find(|run| kinds.contains(&run.kind.as_str()) && run.running(now_ms, lines))
}
/// 今 `now_ms` に、回 `begin` を始めてよいか。`permits` は消していない割り当て（始まりの順）、`runs` は記録の回（古い順）。
pub fn decide(
    now_ms: i64,
    permits: &[Held],
    runs: &[Past],
    begin: &Begin,
    lines: &Lines,
) -> Verdict {
    let (slot, off_kind) = own_permit(now_ms, permits, &begin.key, Some(begin.kind));
    let off_kind = off_kind.map(|permit| permit.id);
    let no = |code: Code, why: Why, wait: bool| Verdict::No {
        code,
        why,
        wait,
        off_kind,
    };
    let partner = light_partner(now_ms, permits, slot);
    let shaped = begin.light_read && begin.light_problem.is_none();
    // 名指しの割り当ては、重なる相手が居る間だけ軽い形で縛る（重ならない時は、名指しの無い割り当てと同じく流せる）。
    let paired = slot.is_some_and(|permit| permit.pair && !permit.light) && partner.is_some();
    if slot.is_some_and(|permit| permit.light) || paired {
        if let Some(problem) = &begin.light_problem {
            let why = if paired {
                Why::PairShape(problem.clone())
            } else {
                Why::LightShape(problem.clone())
            };
            return no(Code::Spent, why, false);
        }
        if paired && !begin.light_read {
            return no(
                Code::Spent,
                Why::PairShape(
                    "軽い形かを読めていない（host が形を読んで渡していない）".to_owned(),
                ),
                false,
            );
        }
        let clash = partner.and_then(|partner| {
            runs.iter().find(|run| {
                run.permit == Some(partner.id)
                    && (run.real_worktree == begin.real_worktree
                        || (begin.target.is_some() && run.target == begin.target))
            })
        });
        if let Some(run) = clash {
            return no(
                Code::Spent,
                Why::LightClash {
                    run: run.id.clone(),
                    same_worktree: run.real_worktree == begin.real_worktree,
                },
                false,
            );
        }
    }
    let used = slot.map(|permit| permit_use(runs, permit, now_ms, lines));
    // 回数は待っても空かないので、ほかの同じ種の待ちより前に見る。
    if let (Some(permit), Some(used)) = (slot, used)
        && let Some(limit) = permit.runs
        && i64::try_from(used.total).unwrap_or(i64::MAX) >= limit
    {
        return no(
            Code::Spent,
            Why::RunsSpent {
                total: used.total,
                runs: limit,
            },
            false,
        );
    }
    // 前の割り当て（別の Key）が、いつまでを過ぎても空いていない間は、自分の割り当ての回を始めない
    // （前もって隣り合わせに置いてあった割り当てでも、残った回の上に重ねない）。軽い割り当てどうしは、
    // 重なる相手として上と下で見る。
    if let Some(why) = held_over_before(now_ms, permits, runs, slot, lines) {
        return no(Code::Busy, why, true);
    }
    // playwright は、流れている撮りが在れば待つ（Chrome は種をまたいで同時に 1 つ。撮りの側は decide_shot）。
    if begin.kind == Kind::Playwright
        && let Some(run) = chrome_running(now_ms, runs, &[SHOT], lines)
    {
        return no(
            Code::Busy,
            Why::BusyKind {
                runs: vec![run.id.clone()],
                pids: Vec::new(),
            },
            true,
        );
    }
    // ほかの同じ種の本数: 記録の流れている回と、ps の process の、多い方。
    // 重なる相手の軽い割り当ての流れている回 1 つと、その子孫の process は数えない（2 つの割り当てでそれぞれ 1 本）。
    let kind = begin.kind.as_str();
    let flowing: Vec<&Past> = runs
        .iter()
        .filter(|run| run.kind == kind && run.running(now_ms, lines) && !idle(run, now_ms))
        .collect();
    let pair = partner.and_then(|partner| {
        flowing
            .iter()
            .find(|run| {
                run.permit == Some(partner.id)
                    && (run.light || run.shaped)
                    && !run.end.as_ref().is_some_and(|end| end.stuck)
            })
            .map(|run| run.id.clone())
    });
    let recorded: Vec<String> = flowing
        .iter()
        .filter(|run| Some(&run.id) != pair.as_ref())
        .map(|run| run.id.clone())
        .collect();
    let pids: Vec<i64> = begin
        .processes
        .iter()
        .filter(|process| pair.is_none() || process.run != pair)
        .map(|process| process.pid)
        .collect();
    if recorded.len().max(pids.len()) >= lines.hand_limit as usize {
        return no(
            Code::Busy,
            Why::BusyKind {
                runs: recorded,
                pids,
            },
            true,
        );
    }
    if let (Some(permit), Some(used)) = (slot, used) {
        // 30 分の回数は待つ間に空きうるので、ほかの同じ種の待ちの後に見る。
        if let Some(per30) = permit.per30
            && i64::try_from(used.window).unwrap_or(i64::MAX) >= per30
        {
            return no(
                Code::Spent,
                Why::Per30Spent {
                    window: used.window,
                    per30,
                    next_ms: used.next_ms,
                    in_permit: used.next_ms.is_some_and(|next| next < permit.until * 1000),
                },
                false,
            );
        }
        // 軽い割り当てが重なっている間は、load の線（50）より先に、重なる間の線（20）を見る（以上なら待つ）。
        if let Some(partner) = partner
            && begin.load1 >= f64::from(lines.light_load)
        {
            return no(
                Code::Busy,
                Why::LightLoad {
                    partner: partner.id,
                },
                true,
            );
        }
        if begin.load1 >= f64::from(lines.load_limit) {
            return no(Code::Busy, Why::LoadLimit, false);
        }
        let cap = match pair_cap(now_ms, permits, permit, paired, shaped, lines) {
            Ok(cap) => cap,
            Err(why) => return no(Code::Busy, why, false),
        };
        return Verdict::Go {
            mode: Mode::Permit,
            permit: Some(permit.id),
            light: permit.light,
            shaped,
            cap,
        };
    }
    // 割り当ての外。軽い割り当てが 2 つ重なっている間は、短い物を流さない。
    if let Some(why) = light_pair(now_ms, permits, lines) {
        return no(Code::Busy, why, false);
    }
    let count = short_count(runs, &begin.key, now_ms, lines);
    let length = if begin.fresh {
        Length::None
    } else {
        match last_length(runs, begin, lines) {
            Length::None if begin.carry => carried_length(runs, begin, lines),
            own => own,
        }
    };
    let over_count = count >= lines.short_count as usize;
    let mut whys = Vec::new();
    if over_count {
        whys.push(ShortWhy::Count(count));
    }
    match length {
        Length::Long => whys.push(ShortWhy::Long),
        Length::None => whys.push(ShortWhy::Unknown),
        Length::Seconds(_) => {}
    }
    if begin.load1 >= f64::from(lines.short_load) {
        whys.push(ShortWhy::Load);
    }
    if begin.render {
        whys.push(ShortWhy::Render);
    }
    if whys.is_empty() {
        return Verdict::Go {
            mode: Mode::Short,
            permit: None,
            light: false,
            shaped,
            cap: None,
        };
    }
    // load だけの越えは、待てば流れる。ほかは、割り当てが無ければ「割り当てが無い」、種が合わない割り当てが在れば「この割り当てでは流せない」。
    let code = if whys == [ShortWhy::Load] {
        Code::Busy
    } else if off_kind.is_some() {
        Code::Spent
    } else {
        Code::NoPermit
    };
    no(code, Why::NotShort(whys), false)
}

/// 名指しの割り当て `permit` の内の回の長さの上限（秒）を、始める時に決める（local-91 の C）。
/// - 重なる間に始めた回（`paired`）: `pair_run_minutes` 分（止まりきる猶予を足す）。
/// - 重ならない時の軽い形の外の回: 後に重なる相手の始まりから止まりきる猶予を引いた時刻まで（1 分も無ければ始めない）。相手が無いか、
///   割り当ての長さの上限より遠ければ、既定のまま（`None`）。
/// - 名指しの割り当てでない・軽い形の回は、既定のまま。
fn pair_cap(
    now_ms: i64,
    permits: &[Held],
    permit: &Held,
    paired: bool,
    shaped: bool,
    lines: &Lines,
) -> Result<Option<i64>, Why> {
    if !permit.pair || permit.light {
        return Ok(None);
    }
    if paired {
        return Ok(Some(
            i64::from(lines.pair_run_minutes) * 60 + STOP_GRACE_SECS,
        ));
    }
    if shaped {
        return Ok(None);
    }
    let Some(next) = next_partner(now_ms, permits, permit) else {
        return Ok(None);
    };
    // 止まりきる猶予を引いた時刻までに止める（相手の始まりには回が残らない。review-11 の 3）。
    let left = next.from - now_ms / 1000 - STOP_GRACE_SECS;
    if left < 60 {
        return Err(Why::PairSoon {
            partner: next.id,
            from: next.from,
        });
    }
    Ok((left < i64::from(lines.max_minutes) * 60).then_some(left))
}

/// 撮りの種の字。
pub const SHOT: &str = "shot";
/// 始めたい撮り（共有の口を開く Chrome）。
#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub key: String,
    /// host で読んだ 1 分の load。
    pub load1: f64,
    /// 軽い割り当ての内では起こせない形なら、その訳（裏で動き続ける Chrome。host が決める）。
    pub light_problem: Option<String>,
}
/// 今 `now_ms` に、撮り `shot` を始めてよいか。`permits` は消していない割り当て（始まりの順）、`runs` は記録の回（古い順）。
///
/// - 自分の割り当ては、種の欄を見ずに引く（撮りだけの軽い割り当て（種 `shot`）も、ほかの種の割り当ても同じ）。回数も数えない。
/// - どこでも: 流れている撮りか playwright の回が在れば待たせる（Chrome は種と割り当てをまたいで同時に 1 つ）。
/// - 軽い割り当ての内: 起こせない形なら流さない。重なる間は、load が線以上なら待たせる。
/// - 割り当ての内: 前の割り当てが空いていなければ待たせる。load が線以上なら始めない。
/// - 割り当ての外: 軽い割り当てが 2 つ重なる間は流さない。短い物の数（種を合わせて）と、短い物の load の線を見る。
pub fn decide_shot(
    now_ms: i64,
    permits: &[Held],
    runs: &[Past],
    shot: &Shot,
    lines: &Lines,
) -> Verdict {
    let (slot, _) = own_permit(now_ms, permits, &shot.key, None);
    let no = |code: Code, why: Why, wait: bool| Verdict::No {
        code,
        why,
        wait,
        off_kind: None,
    };
    let chrome = || {
        chrome_running(now_ms, runs, &[SHOT, Kind::Playwright.as_str()], lines).map(|run| {
            no(
                Code::Busy,
                Why::BusyKind {
                    runs: vec![run.id.clone()],
                    pids: Vec::new(),
                },
                true,
            )
        })
    };
    let Some(permit) = slot else {
        if let Some(why) = light_pair(now_ms, permits, lines) {
            return no(Code::Busy, why, false);
        }
        let count = short_count(runs, &shot.key, now_ms, lines);
        if count >= lines.short_count as usize {
            return no(
                Code::NoPermit,
                Why::NotShort(vec![ShortWhy::Count(count)]),
                false,
            );
        }
        if shot.load1 >= f64::from(lines.short_load) {
            return no(Code::Busy, Why::NotShort(vec![ShortWhy::Load]), false);
        }
        if let Some(busy) = chrome() {
            return busy;
        }
        return Verdict::Go {
            mode: Mode::Short,
            permit: None,
            light: false,
            shaped: false,
            cap: None,
        };
    };
    // 名指しの割り当ての内の撮りも、軽い割り当ての内の撮りと同じに縛る（Chrome は 2 つの割り当てを通じて 1 つ。
    // 裏で動き続ける Chrome は起こさない。重なる間の撮りは軽い撮り（1 回の上限も同じ）。local-91 の C）。
    if permit.light || permit.pair {
        if let Some(problem) = &shot.light_problem {
            return no(Code::Spent, Why::LightShape(problem.clone()), false);
        }
        if let Some(busy) = chrome() {
            return busy;
        }
        if let Some(partner) = light_partner(now_ms, permits, slot)
            && shot.load1 >= f64::from(lines.light_load)
        {
            return no(
                Code::Busy,
                Why::LightLoad {
                    partner: partner.id,
                },
                true,
            );
        }
    }
    if let Some(why) = held_over_before(now_ms, permits, runs, slot, lines) {
        return no(Code::Busy, why, true);
    }
    if shot.load1 >= f64::from(lines.load_limit) {
        return no(Code::Busy, Why::LoadLimit, false);
    }
    if let Some(busy) = chrome() {
        return busy;
    }
    Verdict::Go {
        mode: Mode::Permit,
        permit: Some(permit.id),
        // 名指しの割り当ての内の撮りは、重なるかに依らず軽い撮りと記す（上限は軽い撮りの長さ・Chrome は 1 つの照らしに映る・
        // 軽い形の外の回に数えない。review-11 の 2）。
        light: permit.light || permit.pair,
        shaped: false,
        cap: None,
    }
}
/// 上限で止められた回が、止まりきるまでの猶予（秒）。呼ぶ側は、軽い回と Blender の回を上限で止め、
/// 止まりきるのを少し待つ（穏やかに止めて 10 秒・強く止めて 5 秒）。その間は、まだ空けず、知らせも控えない。
pub const STOP_GRACE_SECS: i64 = 15;

/// 回 1 つの長さの上限（秒）: 軽い割り当ての内の回は `light_run_seconds`、Blender は `blender_run_seconds`
/// （どちらも、止まりきるまでの猶予 [`STOP_GRACE_SECS`] を足す）、ほかは割り当ての長さの上限（`max_minutes`）。
pub fn cap_secs(run: &Past, lines: &Lines) -> i64 {
    if let Some(cap) = run.cap {
        cap
    } else if run.light {
        i64::from(lines.light_run_seconds) + STOP_GRACE_SECS
    } else if run.kind == Kind::Blender.as_str() {
        i64::from(lines.blender_run_seconds) + STOP_GRACE_SECS
    } else {
        i64::from(lines.max_minutes) * 60
    }
}

/// 割り当ての内の回で、まだ流れていると読む物（終わりが無いか、止めきれなかった process が残る）。
fn open_in_permit(run: &Past) -> bool {
    run.mode == Mode::Permit && run.permit.is_some() && run.end.as_ref().is_none_or(|end| end.stuck)
}

/// 割り当て `permit`（いつまでは `until`。Unix の秒）を、いつまでの後も空けない時刻（Unix の秒）:
/// その割り当ての内の流れている回の、始まり + 上限（[`cap_secs`]）のいちばん遅い物。
/// 上限を越えた回は数えない（空ける）。無ければ `None`。
///
/// いつまでが過ぎるまでは `None`（いつまでで空くと読む）。回が流れているだけで、いつまでの直後に続けて置く
/// 割り当てを断らないため。いつまでが過ぎた時に回がまだ流れていれば、そこから空けない。
/// 組み終えて binary を流しているだけの cargo run（[`idle`]）は、空けない訳に数えない。
pub fn held_until(
    now_ms: i64,
    permit: i64,
    until: i64,
    runs: &[Past],
    lines: &Lines,
) -> Option<i64> {
    if until * 1000 > now_ms {
        return None;
    }
    runs.iter()
        .filter(|run| run.permit == Some(permit) && open_in_permit(run) && !idle(run, now_ms))
        .map(|run| run.at_ms / 1000 + cap_secs(run, lines))
        .filter(|until| *until * 1000 > now_ms)
        .max()
}

/// 割り当ての内の流れている回で、上限（[`cap_secs`]）を越えた物か（割り当てを空けて、知らせる）。
///
/// 組み終えて binary を流しているだけの cargo run（[`idle`]）は、初めから空けない訳に数えないので、知らせにもしない。
pub fn over_cap(now_ms: i64, run: &Past, lines: &Lines) -> bool {
    open_in_permit(run)
        && !idle(run, now_ms)
        && (run.at_ms / 1000 + cap_secs(run, lines)) * 1000 <= now_ms
}

/// 流している軽い割り当ての回を止めるか: 回の割り当て `own` が、今重なる相手より後から始まっていて、
/// load が `light_stop_load` を越えていれば、相手の割り当ての番号を返す（先に始まった割り当ての回は止めない）。
/// `own` は、消した後・いつまでを過ぎた後でもよい（回が流れている間は、始めた時の割り当てで見続ける）。
/// `permits` は空けていない割り当て。
pub fn light_stop(
    now_ms: i64,
    own: &Held,
    permits: &[Held],
    load1: f64,
    lines: &Lines,
) -> Option<i64> {
    if !own.joinable() {
        return None;
    }
    let partner = permits
        .iter()
        .find(|permit| permit.joinable() && permit.key != own.key && permit.occupying(now_ms))?;
    (own.from > partner.from && load1 > f64::from(lines.light_stop_load)).then_some(partner.id)
}

/// 組み終えて binary を流しているだけの cargo run か（ほかの cargo を待たせない）。
/// 始まりから 30 秒の内は、組み始める前なので数える。
fn idle(run: &Past, now_ms: i64) -> bool {
    const IDLE_GRACE_MS: i64 = 30_000;
    run.idle && run.kind == Kind::Cargo.as_str() && now_ms - run.at_ms >= IDLE_GRACE_MS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::tests::lines;

    /// 今（ミリ秒）。
    const NOW: i64 = 1_000_000_000;
    const MIN: i64 = 60_000;

    fn held(id: i64, key: &str, from_min: i64, minutes: i64) -> Held {
        Held {
            id,
            key: key.to_owned(),
            from: NOW / 1000 + from_min * 60,
            until: NOW / 1000 + (from_min + minutes) * 60,
            light: false,
            pair: false,
            kinds: Vec::new(),
            runs: None,
            per30: None,
            held_until: None,
        }
    }

    fn named(id: i64, key: &str, from_min: i64, minutes: i64) -> Held {
        Held {
            pair: true,
            kinds: vec![Kind::Cargo, Kind::Vitest],
            ..held(id, key, from_min, minutes)
        }
    }

    /// 軽い形と読んだ回（host が形を読み、訳が無い）。
    fn shaped(key: &str, kind: Kind) -> Begin {
        Begin {
            light_read: true,
            ..begin(key, kind)
        }
    }

    /// 軽い形の外と読んだ回。
    fn unshaped(key: &str, kind: Kind) -> Begin {
        Begin {
            light_read: true,
            light_problem: Some("cargo は debug だけ".to_owned()),
            ..begin(key, kind)
        }
    }

    fn go_cap(verdict: &Verdict) -> Option<(bool, Option<i64>)> {
        match verdict {
            Verdict::Go { shaped, cap, .. } => Some((*shaped, *cap)),
            Verdict::No { .. } => None,
        }
    }

    #[test]
    fn 名指しの割り当ては_重なる間は軽い形だけを流し_回の上限は名指しの線の分() {
        let permits = [named(1, "member-a", -10, 60), light(2, "member-b", -5, 30)];
        let out = decide(
            NOW,
            &permits,
            &[],
            &unshaped("member-a", Kind::Cargo),
            &lines(),
        );
        assert!(matches!(
            out,
            Verdict::No {
                why: Why::PairShape(_),
                code: Code::Spent,
                ..
            }
        ));
        // 形を読んでいない回も、重なる間は流さない（締まる側）。
        let out = decide(
            NOW,
            &permits,
            &[],
            &begin("member-a", Kind::Cargo),
            &lines(),
        );
        assert!(matches!(
            out,
            Verdict::No {
                why: Why::PairShape(_),
                ..
            }
        ));
        let out = decide(
            NOW,
            &permits,
            &[],
            &shaped("member-a", Kind::Cargo),
            &lines(),
        );
        assert_eq!(go_cap(&out), Some((true, Some(10 * 60 + STOP_GRACE_SECS))));
    }

    #[test]
    fn 名指しの割り当ては_重ならない時は軽い形の外も流し_後の相手の始まりまでに上限を切る() {
        // 相手が無ければ、既定の上限のまま。
        let alone = [named(1, "member-a", -10, 60)];
        let out = decide(
            NOW,
            &alone,
            &[],
            &unshaped("member-a", Kind::Cargo),
            &lines(),
        );
        assert_eq!(go_cap(&out), Some((false, None)));
        // 20 分後に始まる相手が在れば、上限を、その始まりの止まりきる猶予の前までに切る。
        let later = [named(1, "member-a", -10, 60), light(2, "member-b", 20, 30)];
        let out = decide(
            NOW,
            &later,
            &[],
            &unshaped("member-a", Kind::Cargo),
            &lines(),
        );
        assert_eq!(go_cap(&out), Some((false, Some(20 * 60 - STOP_GRACE_SECS))));
        // 軽い形の回は切らない（重なっても流してよい形）。
        let out = decide(NOW, &later, &[], &shaped("member-a", Kind::Cargo), &lines());
        assert_eq!(go_cap(&out), Some((true, None)));
        // 残りが 1 分に満たなければ始めない。
        let soon = [
            named(1, "member-a", -10, 60),
            // 猶予を引いて 1 分に満たない（75 - 15 = 60 なら流せる、74 なら流せない）。
            Held {
                from: NOW / 1000 + 60 + STOP_GRACE_SECS - 1,
                ..light(2, "member-b", 0, 30)
            },
        ];
        let out = decide(
            NOW,
            &soon,
            &[],
            &unshaped("member-a", Kind::Cargo),
            &lines(),
        );
        assert!(matches!(
            out,
            Verdict::No {
                why: Why::PairSoon { partner: 2, .. },
                code: Code::Busy,
                ..
            }
        ));
    }

    #[test]
    fn 名指しの割り当てが軽い形の外の回で空けない間は_重ねてよい相手の回も待たせる() {
        // P（member-a の名指し）はいつまでを過ぎ、その内の軽い形の外の回が流れている。L（member-b の軽い割り当て）は P のいつまでちょうどから。
        let mut p = named(1, "member-a", -40, 30);
        p.held_until = Some(NOW / 1000 + 20 * 60);
        let l = light(2, "member-b", -10, 30);
        let permits = [p, l];
        let mut run = past("run-1", "member-a", "cargo", Mode::Permit, 35);
        run.permit = Some(1);
        run.end = None;
        // 別の worktree（同じ worktree は、重なる相手の照らしが先に断る）。
        run.worktree = "/work/tree-b".to_owned();
        run.real_worktree = "/work/tree-b".to_owned();
        let out = decide(
            NOW,
            &permits,
            &[run.clone()],
            &shaped("member-b", Kind::Vitest),
            &lines(),
        );
        assert!(
            matches!(
                out,
                Verdict::No {
                    why: Why::HeldOver { permit: 1, .. },
                    ..
                }
            ),
            "{out:?}"
        );
        // 軽い形の回なら、今までどおり重なる相手として見る（待たせない）。
        run.shaped = true;
        let out = decide(
            NOW,
            &permits,
            &[run],
            &shaped("member-b", Kind::Vitest),
            &lines(),
        );
        assert!(matches!(out, Verdict::Go { .. }), "{out:?}");
    }

    #[test]
    fn 名指しの割り当ての回の決めた上限は_空けない時刻と上限の越えに使う() {
        let mut run = past("run-1", "member-a", "cargo", Mode::Permit, 12);
        run.permit = Some(1);
        run.cap = Some(10 * 60 + STOP_GRACE_SECS);
        assert!(over_cap(NOW, &run, &lines()));
        run.cap = None;
        assert!(!over_cap(NOW, &run, &lines()));
    }

    #[test]
    fn 名指しの割り当ても_後から始まった側の回は重なる間の_load_の線で止める() {
        let first = light(1, "member-a", -20, 60);
        let later = named(2, "member-b", -5, 60);
        let permits = [first.clone(), later.clone()];
        assert_eq!(light_stop(NOW, &later, &permits, 41.0, &lines()), Some(1));
        assert_eq!(light_stop(NOW, &first, &permits, 41.0, &lines()), None);
        // 名指しの無い割り当ては止めない（重ねないので相手が居ない）。
        let heavy = held(3, "member-c", -5, 60);
        assert_eq!(light_stop(NOW, &heavy, &permits, 41.0, &lines()), None);
    }

    fn light(id: i64, key: &str, from_min: i64, minutes: i64) -> Held {
        Held {
            light: true,
            kinds: vec![Kind::Cargo, Kind::Vitest],
            ..held(id, key, from_min, minutes)
        }
    }

    fn begin(key: &str, kind: Kind) -> Begin {
        Begin {
            key: key.to_owned(),
            kind,
            worktree: "/work/tree-a".to_owned(),
            real_worktree: "/work/tree-a".to_owned(),
            repo: Some("/work/repo/.git".to_owned()),
            dir: ".".to_owned(),
            shape: "cargo test".to_owned(),
            print: "print-1".to_owned(),
            load1: 3.0,
            fresh: false,
            carry: true,
            light_problem: None,
            light_read: false,
            target: None,
            render: false,
            processes: Vec::new(),
        }
    }

    /// `ago_min` 分前に始めた回（終わりは無い）。型は [`begin`] と同じ。
    fn past(id: &str, key: &str, kind: &str, mode: Mode, ago_min: i64) -> Past {
        Past {
            id: id.to_owned(),
            key: key.to_owned(),
            kind: kind.to_owned(),
            mode,
            at_ms: NOW - ago_min * MIN,
            permit: None,
            light: false,
            worktree: "/work/tree-a".to_owned(),
            real_worktree: "/work/tree-a".to_owned(),
            repo: Some("/work/repo/.git".to_owned()),
            dir: ".".to_owned(),
            shape: "cargo test".to_owned(),
            print: "print-1".to_owned(),
            target: None,
            shaped: false,
            cap: None,
            idle: false,
            end: None,
        }
    }

    fn ended(mut run: Past, seconds: f64, zero: bool) -> Past {
        run.end = Some(Ended {
            seconds,
            zero,
            stopped: false,
            stuck: false,
            built: None,
        });
        run
    }

    fn code(verdict: &Verdict) -> Option<Code> {
        match verdict {
            Verdict::Go { .. } => None,
            Verdict::No { code, .. } => Some(*code),
        }
    }

    #[test]
    fn 割り当てが無く前の回を知らなければ_割り当てが無いと断る() {
        let verdict = decide(NOW, &[], &[], &begin("member-a", Kind::Cargo), &lines());
        assert_eq!(
            verdict,
            Verdict::No {
                code: Code::NoPermit,
                why: Why::NotShort(vec![ShortWhy::Unknown]),
                wait: false,
                off_kind: None
            }
        );
    }

    #[test]
    fn 自分の割り当ての内なら流す() {
        let permits = [held(1, "member-a", -5, 30)];
        assert_eq!(
            decide(
                NOW,
                &permits,
                &[],
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::Go {
                mode: Mode::Permit,
                permit: Some(1),
                light: false,
                shaped: false,
                cap: None,
            }
        );
        // ほかの Key の割り当て・まだ始まっていない割り当て・過ぎた割り当ては、自分の割り当てでない。
        for other in [
            held(1, "member-b", -5, 30),
            held(1, "member-a", 5, 30),
            held(1, "member-a", -40, 30),
        ] {
            let verdict = decide(
                NOW,
                &[other],
                &[],
                &begin("member-a", Kind::Cargo),
                &lines(),
            );
            assert_eq!(code(&verdict), Some(Code::NoPermit));
        }
    }

    #[test]
    fn 割り当ての内でも_load_が線以上なら待てと断る() {
        let permits = [held(1, "member-a", -5, 30)];
        let mut b = begin("member-a", Kind::Cargo);
        b.load1 = 50.0;
        let verdict = decide(NOW, &permits, &[], &b, &lines());
        assert_eq!(
            verdict,
            Verdict::No {
                code: Code::Busy,
                why: Why::LoadLimit,
                wait: false,
                off_kind: None
            }
        );
        b.load1 = 49.9;
        assert!(matches!(
            decide(NOW, &permits, &[], &b, &lines()),
            Verdict::Go { .. }
        ));
    }

    #[test]
    fn 前の回が零で短く終わっていれば_割り当ての外でも短い物として流す() {
        let runs = [ended(
            past("r1", "member-b", "cargo", Mode::Permit, 50),
            12.0,
            true,
        )];
        assert_eq!(
            decide(NOW, &[], &runs, &begin("member-a", Kind::Cargo), &lines()),
            Verdict::Go {
                mode: Mode::Short,
                permit: None,
                light: false,
                shaped: false,
                cap: None,
            }
        );
    }

    #[test]
    fn 前の回が落ちただけなら初回のまま_六十秒以上なら短い物でない() {
        let failed = [ended(
            past("r1", "member-a", "cargo", Mode::Permit, 50),
            5.0,
            false,
        )];
        assert_eq!(
            decide(NOW, &[], &failed, &begin("member-a", Kind::Cargo), &lines()),
            Verdict::No {
                code: Code::NoPermit,
                why: Why::NotShort(vec![ShortWhy::Unknown]),
                wait: false,
                off_kind: None
            }
        );
        // 後に短い回が在っても、長い回が 1 つでも在れば短い物でない。
        let long = [
            ended(
                past("r1", "member-a", "cargo", Mode::Permit, 50),
                60.0,
                true,
            ),
            ended(
                past("r2", "member-a", "cargo", Mode::Permit, 40),
                10.0,
                true,
            ),
        ];
        assert_eq!(
            decide(NOW, &[], &long, &begin("member-a", Kind::Cargo), &lines()),
            Verdict::No {
                code: Code::NoPermit,
                why: Why::NotShort(vec![ShortWhy::Long]),
                wait: false,
                off_kind: None
            }
        );
    }

    #[test]
    fn 止めた回と素の回と_push_の確かめは_長さの覚えにしない() {
        let mut stopped = ended(
            past("r1", "member-a", "cargo", Mode::Permit, 50),
            10.0,
            true,
        );
        stopped.end.as_mut().expect("終わり").stopped = true;
        let raw = ended(past("r2", "member-a", "cargo", Mode::Raw, 45), 10.0, true);
        let push = ended(past("r3", "member-a", "cargo", Mode::Push, 40), 10.0, true);
        let verdict = decide(
            NOW,
            &[],
            &[stopped, raw, push],
            &begin("member-a", Kind::Cargo),
            &lines(),
        );
        assert_eq!(code(&verdict), Some(Code::NoPermit));
    }

    #[test]
    fn 組んだ_binary_が起きた回は_終わり方を問わず長さの覚えになる() {
        let mut server = ended(
            past("r1", "member-a", "cargo", Mode::Permit, 50),
            900.0,
            false,
        );
        server.end.as_mut().expect("終わり").built = Some(20.0);
        assert!(matches!(
            decide(
                NOW,
                &[],
                &[server],
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::Go {
                mode: Mode::Short,
                ..
            }
        ));
    }

    #[test]
    fn 指紋か_folder_が違えば別の型_作り物が無ければ初回() {
        let runs = [ended(
            past("r1", "member-a", "cargo", Mode::Permit, 50),
            12.0,
            true,
        )];
        let mut other_print = begin("member-a", Kind::Cargo);
        other_print.print = "print-2".to_owned();
        assert_eq!(
            code(&decide(NOW, &[], &runs, &other_print, &lines())),
            Some(Code::NoPermit)
        );
        let mut other_dir = begin("member-a", Kind::Cargo);
        other_dir.dir = "crates/x".to_owned();
        assert_eq!(
            code(&decide(NOW, &[], &runs, &other_dir, &lines())),
            Some(Code::NoPermit)
        );
        let mut fresh = begin("member-a", Kind::Cargo);
        fresh.fresh = true;
        assert_eq!(
            code(&decide(NOW, &[], &runs, &fresh, &lines())),
            Some(Code::NoPermit)
        );
    }

    #[test]
    fn 長さの覚えは_同じ_repo_の別の_worktree_から引き継ぐ() {
        let runs = [ended(
            past("r1", "member-b", "cargo", Mode::Permit, 50),
            12.0,
            true,
        )];
        let mut b = begin("member-a", Kind::Cargo);
        b.worktree = "/work/tree-b".to_owned();
        assert!(matches!(
            decide(NOW, &[], &runs, &b, &lines()),
            Verdict::Go { .. }
        ));
        // 引き継がない形（共有の出力先など）では、初回のまま。
        b.carry = false;
        assert_eq!(
            code(&decide(NOW, &[], &runs, &b, &lines())),
            Some(Code::NoPermit)
        );
        // 別の worktree の長い回では締めない（短い回だけを引き継ぐ）。
        b.carry = true;
        let long_elsewhere = [
            ended(
                past("r1", "member-b", "cargo", Mode::Permit, 50),
                12.0,
                true,
            ),
            ended(
                past("r2", "member-b", "cargo", Mode::Permit, 40),
                200.0,
                true,
            ),
        ];
        assert!(matches!(
            decide(NOW, &[], &long_elsewhere, &b, &lines()),
            Verdict::Go { .. }
        ));
        // 別の repo からは引き継がない。
        b.repo = Some("/work/other/.git".to_owned());
        assert_eq!(
            code(&decide(NOW, &[], &runs, &b, &lines())),
            Some(Code::NoPermit)
        );
    }

    #[test]
    fn 三十分の内に割り当ての外で三回流していれば断る_種を合わせて数える() {
        let mut runs = vec![ended(
            past("r0", "member-a", "cargo", Mode::Short, 50),
            12.0,
            true,
        )];
        for (i, kind) in ["cargo", "vitest", "shot"].iter().enumerate() {
            let ago = 5 + i64::try_from(i).expect("数");
            runs.push(ended(
                past(&format!("s{i}"), "member-a", kind, Mode::Short, ago),
                5.0,
                true,
            ));
        }
        assert_eq!(
            decide(NOW, &[], &runs, &begin("member-a", Kind::Cargo), &lines()),
            Verdict::No {
                code: Code::NoPermit,
                why: Why::NotShort(vec![ShortWhy::Count(3)]),
                wait: false,
                off_kind: None
            }
        );
        // ほかの Key の回・窓の外の回は数えない。
        assert!(matches!(
            decide(NOW, &[], &runs, &begin("member-b", Kind::Cargo), &lines()),
            Verdict::Go { .. }
        ));
        assert_eq!(short_count(&runs, "member-a", NOW + 26 * MIN, &lines()), 0);
    }

    #[test]
    fn 短い物でも_load_が線以上なら待てと断る() {
        let runs = [ended(
            past("r1", "member-a", "cargo", Mode::Permit, 50),
            12.0,
            true,
        )];
        let mut b = begin("member-a", Kind::Cargo);
        b.load1 = 20.0;
        assert_eq!(
            decide(NOW, &[], &runs, &b, &lines()),
            Verdict::No {
                code: Code::Busy,
                why: Why::NotShort(vec![ShortWhy::Load]),
                wait: false,
                off_kind: None
            }
        );
        // 長さも知らなければ、load だけの越えでないので「割り当てが無い」。
        b.print = "print-2".to_owned();
        assert_eq!(
            code(&decide(NOW, &[], &runs, &b, &lines())),
            Some(Code::NoPermit)
        );
    }

    #[test]
    fn ほかの同じ種が流れていれば待たせる_記録の回も_ps_の_process_も数える() {
        let permits = [held(1, "member-a", -5, 30)];
        // 記録の流れている回。
        let runs = [past("r1", "member-b", "cargo", Mode::Short, 2)];
        assert_eq!(
            decide(
                NOW,
                &permits,
                &runs,
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::No {
                code: Code::Busy,
                why: Why::BusyKind {
                    runs: vec!["r1".to_owned()],
                    pids: Vec::new()
                },
                wait: true,
                off_kind: None
            }
        );
        // 種が違えば並ぶ。
        assert!(matches!(
            decide(
                NOW,
                &permits,
                &runs,
                &begin("member-a", Kind::Vitest),
                &lines()
            ),
            Verdict::Go { .. }
        ));
        // ps の process。
        let mut b = begin("member-a", Kind::Cargo);
        b.processes = vec![Proc {
            pid: 4242,
            run: None,
        }];
        assert_eq!(
            code(&decide(NOW, &permits, &[], &b, &lines())),
            Some(Code::Busy)
        );
    }

    #[test]
    fn 終わった回_素の回_九十分より前の回は_流れていると数えない() {
        let permits = [held(1, "member-a", -5, 30)];
        let done = ended(past("r1", "member-b", "cargo", Mode::Short, 2), 5.0, true);
        let raw = past("r2", "member-b", "cargo", Mode::Raw, 2);
        let old = past("r3", "member-b", "cargo", Mode::Permit, 91);
        let runs = [done, raw, old];
        assert!(matches!(
            decide(
                NOW,
                &permits,
                &runs,
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::Go { .. }
        ));
        // 止めきれなかった回は、終わりが在っても、残りが居る間は流れている。
        let mut stuck = ended(
            past("r4", "member-b", "cargo", Mode::Permit, 200),
            300.0,
            false,
        );
        stuck.end.as_mut().expect("終わり").stuck = true;
        assert_eq!(
            code(&decide(
                NOW,
                &permits,
                &[stuck],
                &begin("member-a", Kind::Cargo),
                &lines()
            )),
            Some(Code::Busy)
        );
    }

    #[test]
    fn 組み終えた_cargo_run_は待たせない_始まりから三十秒の内は数える() {
        let permits = [held(1, "member-a", -5, 30)];
        let mut server = past("r1", "member-b", "cargo", Mode::Permit, 10);
        server.idle = true;
        assert!(matches!(
            decide(
                NOW,
                &permits,
                &[server.clone()],
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::Go { .. }
        ));
        server.at_ms = NOW - 29_000;
        assert_eq!(
            code(&decide(
                NOW,
                &permits,
                &[server],
                &begin("member-a", Kind::Cargo),
                &lines()
            )),
            Some(Code::Busy)
        );
    }

    #[test]
    fn 回数を使い切れば_ほかが流れていても_この割り当てでは流せないと断る() {
        let mut permit = held(1, "member-a", -20, 60);
        permit.runs = Some(2);
        let mut runs = Vec::new();
        for (i, zero) in [true, false].into_iter().enumerate() {
            // 落ちた回も数える。
            let ago = 10 + i64::try_from(i).expect("数");
            let mut run = ended(
                past(&format!("r{i}"), "member-a", "cargo", Mode::Permit, ago),
                5.0,
                zero,
            );
            run.permit = Some(1);
            runs.push(run);
        }
        runs.push(past("other", "member-b", "cargo", Mode::Short, 1));
        assert_eq!(
            decide(
                NOW,
                &[permit],
                &runs,
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::No {
                code: Code::Spent,
                why: Why::RunsSpent { total: 2, runs: 2 },
                wait: false,
                off_kind: None
            }
        );
    }

    #[test]
    fn 割り当ての回数に_短い物_push_の確かめ_撮り_ほかの割り当ての回は数えない() {
        let mut permit = held(1, "member-a", -20, 60);
        permit.runs = Some(1);
        let mut other = ended(past("r1", "member-a", "cargo", Mode::Permit, 15), 5.0, true);
        other.permit = Some(99);
        let mut shot = ended(past("r2", "member-a", "shot", Mode::Permit, 14), 5.0, true);
        shot.permit = Some(1);
        let short = ended(past("r3", "member-a", "cargo", Mode::Short, 13), 5.0, true);
        let mut push = ended(past("r4", "member-a", "cargo", Mode::Push, 12), 5.0, true);
        push.permit = Some(1);
        let runs = [other, shot, short, push];
        assert_eq!(permit_use(&runs, &permit, NOW, &lines()).total, 0);
        // 素の回は数える。
        let mut raw = ended(past("r5", "member-a", "cargo", Mode::Raw, 11), 5.0, true);
        raw.permit = Some(1);
        assert_eq!(permit_use(&[raw], &permit, NOW, &lines()).total, 1);
    }

    #[test]
    fn 三十分の回数を使い切れば断り_次に流せる時刻を出す() {
        let mut permit = held(1, "member-a", -50, 60);
        permit.runs = Some(10);
        permit.per30 = Some(2);
        let mut runs = Vec::new();
        for (i, ago) in [40, 25, 10].into_iter().enumerate() {
            let mut run = ended(
                past(&format!("r{i}"), "member-a", "cargo", Mode::Permit, ago),
                5.0,
                true,
            );
            run.permit = Some(1);
            runs.push(run);
        }
        // 窓の内は 25 分前と 10 分前の 2 回。次は、25 分前の回が窓を出る 5 分後（割り当ては 10 分後まで）。
        assert_eq!(
            decide(
                NOW,
                &[permit.clone()],
                &runs,
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::No {
                code: Code::Spent,
                why: Why::Per30Spent {
                    window: 2,
                    per30: 2,
                    next_ms: Some(NOW + 5 * MIN),
                    in_permit: true
                },
                wait: false,
                off_kind: None
            }
        );
        // 次の時刻が割り当ての終わりより後なら、この割り当てではもう流せない。
        permit.until = NOW / 1000 + 4 * 60;
        let verdict = decide(
            NOW,
            &[permit],
            &runs,
            &begin("member-a", Kind::Cargo),
            &lines(),
        );
        assert!(matches!(
            verdict,
            Verdict::No {
                why: Why::Per30Spent {
                    in_permit: false,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn 種の合わない命令は_割り当てが無いものとして短い物の線で判じる() {
        let mut permit = held(1, "member-a", -5, 30);
        permit.kinds = vec![Kind::Vitest];
        permit.runs = Some(5);
        // 短い物に当たれば、短い物として流れる（割り当ての回数に入らない）。
        let runs = [ended(
            past("r1", "member-a", "cargo", Mode::Permit, 50),
            12.0,
            true,
        )];
        assert_eq!(
            decide(
                NOW,
                &[permit.clone()],
                &runs,
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::Go {
                mode: Mode::Short,
                permit: None,
                light: false,
                shaped: false,
                cap: None,
            }
        );
        // 当たらなければ「この割り当てでは流せない」。load だけの越えは待て。
        assert_eq!(
            decide(
                NOW,
                &[permit.clone()],
                &[],
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::No {
                code: Code::Spent,
                why: Why::NotShort(vec![ShortWhy::Unknown]),
                wait: false,
                off_kind: Some(1)
            }
        );
        let mut b = begin("member-a", Kind::Cargo);
        b.load1 = 25.0;
        assert_eq!(
            code(&decide(NOW, &[permit], &runs, &b, &lines())),
            Some(Code::Busy)
        );
    }

    #[test]
    fn 軽い割り当ての内で_受けない形は断る() {
        let permits = [light(1, "member-a", -5, 30)];
        let mut b = begin("member-a", Kind::Cargo);
        b.light_problem = Some("--release は受けない".to_owned());
        assert_eq!(
            decide(NOW, &permits, &[], &b, &lines()),
            Verdict::No {
                code: Code::Spent,
                why: Why::LightShape("--release は受けない".to_owned()),
                wait: false,
                off_kind: None
            }
        );
        // 重い割り当ての内なら、形は見ない。
        let heavy = [held(1, "member-a", -5, 30)];
        assert!(matches!(
            decide(NOW, &heavy, &[], &b, &lines()),
            Verdict::Go { .. }
        ));
    }

    #[test]
    fn 重なる相手の割り当ての回と_同じ_worktree_か出力先なら断る() {
        let permits = [light(1, "member-b", -10, 30), light(2, "member-a", -5, 30)];
        // 相手の割り当ての終わった回が、同じ worktree を使った。
        let mut theirs = ended(past("r1", "member-b", "cargo", Mode::Permit, 8), 20.0, true);
        theirs.permit = Some(1);
        theirs.light = true;
        theirs.target = Some("/work/target-b".to_owned());
        let b = begin("member-a", Kind::Vitest);
        assert_eq!(
            decide(NOW, &permits, &[theirs.clone()], &b, &lines()),
            Verdict::No {
                code: Code::Spent,
                why: Why::LightClash {
                    run: "r1".to_owned(),
                    same_worktree: true
                },
                wait: false,
                off_kind: None
            }
        );
        // 字の path が違っても、実の path が同じなら断る（symlink を通した path）。
        let mut linked = begin("member-a", Kind::Vitest);
        linked.worktree = "/link/tree-a".to_owned();
        assert!(matches!(
            decide(NOW, &permits, &[theirs.clone()], &linked, &lines()),
            Verdict::No {
                why: Why::LightClash {
                    same_worktree: true,
                    ..
                },
                ..
            }
        ));
        // 別の worktree でも、同じ出力先なら断る。別なら流す。
        let mut other = begin("member-a", Kind::Vitest);
        other.worktree = "/work/tree-b".to_owned();
        other.real_worktree = "/work/tree-b".to_owned();
        other.target = Some("/work/target-b".to_owned());
        assert!(matches!(
            decide(NOW, &permits, &[theirs.clone()], &other, &lines()),
            Verdict::No {
                why: Why::LightClash {
                    same_worktree: false,
                    ..
                },
                ..
            }
        ));
        other.target = Some("/work/target-a".to_owned());
        assert_eq!(
            decide(NOW, &permits, &[theirs], &other, &lines()),
            Verdict::Go {
                mode: Mode::Permit,
                permit: Some(2),
                light: true,
                shaped: false,
                cap: None,
            }
        );
    }

    #[test]
    fn 重なる二つの軽い割り当てで_同じ種を一本ずつ流せる() {
        let permits = [light(1, "member-b", -10, 30), light(2, "member-a", -5, 30)];
        let mut theirs = past("r1", "member-b", "cargo", Mode::Permit, 2);
        theirs.permit = Some(1);
        theirs.light = true;
        theirs.worktree = "/work/tree-b".to_owned();
        theirs.real_worktree = "/work/tree-b".to_owned();
        let mut b = begin("member-a", Kind::Cargo);
        // 相手の回の子孫の process は数えない。無関係の process は数える。
        b.processes = vec![Proc {
            pid: 500,
            run: Some("r1".to_owned()),
        }];
        assert!(matches!(
            decide(NOW, &permits, &[theirs.clone()], &b, &lines()),
            Verdict::Go { light: true, .. }
        ));
        b.processes.push(Proc {
            pid: 600,
            run: None,
        });
        assert_eq!(
            decide(NOW, &permits, &[theirs], &b, &lines()),
            Verdict::No {
                code: Code::Busy,
                why: Why::BusyKind {
                    runs: Vec::new(),
                    pids: vec![600]
                },
                wait: true,
                off_kind: None
            }
        );
    }

    #[test]
    fn 軽い割り当てが重なる間は_load_が二十以上なら待たせる_五十以上でも断らずに待つ() {
        let permits = [light(1, "member-b", -10, 30), light(2, "member-a", -5, 30)];
        let mut b = begin("member-a", Kind::Cargo);
        for load in [20.0, 55.0] {
            b.load1 = load;
            assert_eq!(
                decide(NOW, &permits, &[], &b, &lines()),
                Verdict::No {
                    code: Code::Busy,
                    why: Why::LightLoad { partner: 1 },
                    wait: true,
                    off_kind: None
                }
            );
        }
        // 重なっていなければ、20 以上でも流す（50 の線だけ）。
        b.load1 = 30.0;
        let alone = [light(2, "member-a", -5, 30)];
        assert!(matches!(
            decide(NOW, &alone, &[], &b, &lines()),
            Verdict::Go { .. }
        ));
    }

    #[test]
    fn 軽い割り当てが二つ重なる間は_割り当ての外の短い物を流さない() {
        let permits = [light(1, "member-b", -10, 30), light(2, "member-c", -5, 30)];
        let runs = [ended(
            past("r1", "member-a", "cargo", Mode::Permit, 50),
            12.0,
            true,
        )];
        assert_eq!(
            decide(
                NOW,
                &permits,
                &runs,
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::No {
                code: Code::Busy,
                why: Why::LightPair {
                    until: NOW / 1000 + 20 * 60
                },
                wait: false,
                off_kind: None
            }
        );
        // 1 つだけなら流す。
        assert!(matches!(
            decide(
                NOW,
                &permits[..1],
                &runs,
                &begin("member-a", Kind::Cargo),
                &lines()
            ),
            Verdict::Go {
                mode: Mode::Short,
                ..
            }
        ));
    }

    #[test]
    fn 重なる間に_load_が四十を越えたら_後から始まった割り当ての回を止める() {
        let permits = [light(1, "member-b", -10, 30), light(2, "member-a", -5, 30)];
        let (first, second) = (&permits[0], &permits[1]);
        assert_eq!(light_stop(NOW, second, &permits, 40.1, &lines()), Some(1));
        // 線ちょうどは止めない。先に始まった割り当ての回は止めない。
        assert_eq!(light_stop(NOW, second, &permits, 40.0, &lines()), None);
        assert_eq!(light_stop(NOW, first, &permits, 90.0, &lines()), None);
        // 重なっていなければ止めない。軽くない割り当ての回も止めない。
        assert_eq!(light_stop(NOW, second, &permits[1..], 90.0, &lines()), None);
        let heavy = held(2, "member-a", -5, 30);
        assert_eq!(light_stop(NOW, &heavy, &permits[..1], 90.0, &lines()), None);
        // 自分の割り当てが消えた後（効いている割り当てに無い）も、相手が効いていれば止める。
        assert_eq!(
            light_stop(NOW, second, &permits[..1], 40.1, &lines()),
            Some(1)
        );
    }

    /// いつまでが過ぎた割り当ての、いつまで（Unix の秒）。
    const PAST: i64 = NOW / 1000 - 1;

    #[test]
    fn いつまでの前は空けない時刻を付けず_過ぎた後だけ付ける() {
        let mut heavy = past("r1", "member-a", "cargo", Mode::Permit, 40);
        heavy.permit = Some(1);
        // いつまでが先（今より後）なら、回が流れていても、いつまでで空くと読む。
        assert_eq!(
            held_until(NOW, 1, NOW / 1000 + 1, &[heavy.clone()], &lines()),
            None
        );
        // いつまでちょうど・過ぎた後は、回の始まり + 上限まで空けない。
        for until in [NOW / 1000, PAST] {
            assert_eq!(
                held_until(NOW, 1, until, &[heavy.clone()], &lines()),
                Some(NOW / 1000 + 20 * 60)
            );
        }
    }

    #[test]
    fn 組み終えた_cargo_run_は_割り当てを空けない訳に数えない() {
        let mut server = past("r1", "member-a", "cargo", Mode::Permit, 10);
        server.permit = Some(1);
        assert_eq!(
            held_until(NOW, 1, PAST, &[server.clone()], &lines()),
            Some(NOW / 1000 + 50 * 60)
        );
        server.idle = true;
        assert_eq!(held_until(NOW, 1, PAST, &[server.clone()], &lines()), None);
        // 上限を越えても、知らせる物にしない。
        server.at_ms = NOW - 61 * MIN;
        assert!(!over_cap(NOW, &server, &lines()));
        server.idle = false;
        assert!(over_cap(NOW, &server, &lines()));
        // 始まりから 30 秒の内は、組み始める前なので数える。cargo でない種の idle は見ない。
        let mut fresh = past("r2", "member-a", "cargo", Mode::Permit, 0);
        fresh.permit = Some(1);
        fresh.at_ms = NOW - 29_000;
        fresh.idle = true;
        assert!(held_until(NOW, 1, PAST, &[fresh], &lines()).is_some());
        let mut other = past("r3", "member-a", "vitest", Mode::Permit, 10);
        other.permit = Some(1);
        other.idle = true;
        assert!(held_until(NOW, 1, PAST, &[other], &lines()).is_some());
    }

    #[test]
    fn 流れている回が在る間は_種ごとの上限まで割り当てを空けない() {
        let mut heavy = past("r1", "member-a", "cargo", Mode::Permit, 40);
        heavy.permit = Some(1);
        // 重い割り当ての回は、始まりから 60 分まで。
        assert_eq!(cap_secs(&heavy, &lines()), 3600);
        assert_eq!(
            held_until(NOW, 1, PAST, &[heavy.clone()], &lines()),
            Some(NOW / 1000 + 20 * 60)
        );
        assert!(!over_cap(NOW, &heavy, &lines()));
        // ほかの割り当ての回・終わった回・短い物は数えない。
        assert_eq!(held_until(NOW, 2, PAST, &[heavy.clone()], &lines()), None);
        assert_eq!(
            held_until(NOW, 1, PAST, &[ended(heavy.clone(), 5.0, true)], &lines()),
            None
        );
        let mut short = heavy.clone();
        short.mode = Mode::Short;
        assert_eq!(held_until(NOW, 1, PAST, &[short], &lines()), None);
        // 上限を越えたら空ける（知らせる物になる）。
        heavy.at_ms = NOW - 60 * MIN;
        assert_eq!(held_until(NOW, 1, PAST, &[heavy.clone()], &lines()), None);
        assert!(over_cap(NOW, &heavy, &lines()));
        // 止めきれなかった process が残る回は、終わりが在っても流れている。
        let mut stuck = ended(
            past("r2", "member-a", "cargo", Mode::Permit, 10),
            300.0,
            false,
        );
        stuck.permit = Some(1);
        stuck.end.as_mut().expect("終わり").stuck = true;
        assert_eq!(
            held_until(NOW, 1, PAST, &[stuck], &lines()),
            Some(NOW / 1000 + 50 * 60)
        );
    }

    #[test]
    fn 軽い割り当ての回は五分_blender_は十分が上限_止まりきる猶予を足す() {
        let mut light_run = past("r1", "member-a", "cargo", Mode::Permit, 4);
        light_run.permit = Some(1);
        light_run.light = true;
        assert_eq!(cap_secs(&light_run, &lines()), 300 + STOP_GRACE_SECS);
        assert_eq!(
            held_until(NOW, 1, PAST, &[light_run.clone()], &lines()),
            Some(NOW / 1000 + 60 + STOP_GRACE_SECS)
        );
        // 上限ちょうどでは、まだ空けない（呼ぶ側が止めた回が、止まりきるまでの間）。
        light_run.at_ms = NOW - 5 * MIN;
        assert!(!over_cap(NOW, &light_run, &lines()));
        light_run.at_ms = NOW - 5 * MIN - STOP_GRACE_SECS * 1000;
        assert!(over_cap(NOW, &light_run, &lines()));
        let mut blender = past("r2", "member-a", "blender", Mode::Permit, 9);
        blender.permit = Some(1);
        assert_eq!(cap_secs(&blender, &lines()), 600 + STOP_GRACE_SECS);
        assert!(!over_cap(NOW, &blender, &lines()));
        blender.at_ms = NOW - 10 * MIN - STOP_GRACE_SECS * 1000;
        assert!(over_cap(NOW, &blender, &lines()));
    }

    #[test]
    fn 前の割り当ての回が残る間は_隣り合わせの後の割り当ての回を待たせる() {
        // 前の割り当て（member-b）は 1 分前にいつまでを過ぎたが、流れている回が在って 30 分後まで空けない。
        let mut before = held(1, "member-b", -31, 30);
        before.held_until = Some(NOW / 1000 + 30 * 60);
        let own = held(2, "member-a", -1, 30);
        let vitest = begin("member-a", Kind::Vitest);
        assert_eq!(
            decide(NOW, &[before.clone(), own.clone()], &[], &vitest, &lines()),
            Verdict::No {
                code: Code::Busy,
                why: Why::HeldOver {
                    permit: 1,
                    until: NOW / 1000 + 30 * 60
                },
                wait: true,
                off_kind: None
            }
        );
        // 空いた後（空けない時刻が無い・過ぎた）は始まる。
        before.held_until = None;
        assert!(matches!(
            decide(NOW, &[before.clone(), own.clone()], &[], &vitest, &lines()),
            Verdict::Go {
                mode: Mode::Permit,
                ..
            }
        ));
        before.held_until = Some(NOW / 1000);
        assert!(matches!(
            decide(NOW, &[before.clone(), own], &[], &vitest, &lines()),
            Verdict::Go {
                mode: Mode::Permit,
                ..
            }
        ));
        // 割り当ての外の回は、今までどおり（ほかの Key の割り当てとは別に判じる）: この断りにはならない。
        before.held_until = Some(NOW / 1000 + 30 * 60);
        assert!(!matches!(
            decide(
                NOW,
                &[before],
                &[],
                &begin("member-c", Kind::Vitest),
                &lines()
            ),
            Verdict::No {
                why: Why::HeldOver { .. },
                ..
            }
        ));
    }

    #[test]
    fn 空けていない軽い割り当ても_重なる相手として見る() {
        // 相手（member-b）の軽い割り当ては過ぎたが、回が残っていて空けていない。
        let mut theirs_permit = light(1, "member-b", -21, 20);
        theirs_permit.held_until = Some(NOW / 1000 + 200);
        let permits = [theirs_permit, light(2, "member-a", -1, 20)];
        let mut theirs = past("r1", "member-b", "cargo", Mode::Permit, 2);
        theirs.permit = Some(1);
        theirs.light = true;
        // 相手の回が使った worktree では流さない。
        assert!(matches!(
            decide(
                NOW,
                &permits,
                &[theirs.clone()],
                &begin("member-a", Kind::Vitest),
                &lines()
            ),
            Verdict::No {
                why: Why::LightClash { .. },
                ..
            }
        ));
        // 重なる間の load の線（20）と、心拍の止め（40 を越えたら、後から始まった方）。
        let mut other = begin("member-a", Kind::Vitest);
        other.worktree = "/work/tree-b".to_owned();
        other.real_worktree = "/work/tree-b".to_owned();
        other.load1 = 20.0;
        assert!(matches!(
            decide(NOW, &permits, &[theirs], &other, &lines()),
            Verdict::No {
                why: Why::LightLoad { partner: 1 },
                ..
            }
        ));
        assert_eq!(
            light_stop(NOW, &permits[1], &permits[..1], 40.1, &lines()),
            Some(1)
        );
        // 割り当ての外の短い物も、2 つ重なる間は流さない。
        assert!(matches!(
            decide(
                NOW,
                &permits,
                &[],
                &begin("member-c", Kind::Vitest),
                &lines()
            ),
            Verdict::No {
                why: Why::LightPair { .. },
                ..
            }
        ));
    }

    #[test]
    fn blender_の_render_は_割り当ての外では流さない() {
        let mut b = begin("member-a", Kind::Blender);
        b.shape = "blender".to_owned();
        b.render = true;
        let mut run = ended(
            past("r1", "member-a", "blender", Mode::Permit, 50),
            12.0,
            true,
        );
        run.shape = "blender".to_owned();
        assert_eq!(
            decide(NOW, &[], &[run], &b, &lines()),
            Verdict::No {
                code: Code::NoPermit,
                why: Why::NotShort(vec![ShortWhy::Render]),
                wait: false,
                off_kind: None
            }
        );
        let permits = [held(1, "member-a", -5, 30)];
        assert!(matches!(
            decide(NOW, &permits, &[], &b, &lines()),
            Verdict::Go { .. }
        ));
    }

    fn shot(key: &str, load1: f64) -> Shot {
        Shot {
            key: key.to_owned(),
            load1,
            light_problem: None,
        }
    }

    fn why(verdict: &Verdict) -> Option<(Code, &Why, bool)> {
        match verdict {
            Verdict::No {
                code, why, wait, ..
            } => Some((*code, why, *wait)),
            Verdict::Go { .. } => None,
        }
    }

    #[test]
    fn a_shot_is_not_remembered_as_the_length_of_a_run() {
        let l = lines();
        // 形の字が合う撮りの回が 0 で短く終わっていても、命令の前の回の長さには使わない。
        let shot_run = ended(past("shot-1", "member-a", SHOT, Mode::Short, 5), 4.0, true);
        let verdict = decide(NOW, &[], &[shot_run], &begin("member-a", Kind::Cargo), &l);
        assert!(matches!(
            why(&verdict),
            Some((Code::NoPermit, Why::NotShort(_), false))
        ));
        // 同じ形の命令の回なら、短い物として通る。
        let run = ended(
            past("run-1", "member-a", "cargo", Mode::Short, 5),
            4.0,
            true,
        );
        let verdict = decide(NOW, &[], &[run], &begin("member-a", Kind::Cargo), &l);
        assert!(matches!(
            verdict,
            Verdict::Go {
                mode: Mode::Short,
                ..
            }
        ));
    }

    #[test]
    fn shot_outside_permit_is_short_until_count_or_load() {
        let l = lines();
        // 割り当てが無く、短い物が線より少なく、load が線より低ければ、短い物として通る。
        let two = [
            ended(past("r1", "member-a", "cargo", Mode::Short, 5), 5.0, true),
            ended(past("r2", "member-a", SHOT, Mode::Short, 3), 5.0, true),
        ];
        assert_eq!(
            decide_shot(NOW, &[], &two, &shot("member-a", 3.0), &l),
            Verdict::Go {
                mode: Mode::Short,
                permit: None,
                light: false,
                shaped: false,
                cap: None,
            }
        );
        // 短い物の数は、種を合わせて数える（撮りも、手で流した命令も）。ほかの Key の回・窓の外の回は数えない。
        let mut three = two.to_vec();
        three.push(ended(
            past("r3", "member-a", "vitest", Mode::Short, 1),
            5.0,
            true,
        ));
        three.push(ended(
            past("r4", "member-b", SHOT, Mode::Short, 1),
            5.0,
            true,
        ));
        let full = decide_shot(NOW, &[], &three, &shot("member-a", 3.0), &l);
        assert_eq!(
            why(&full),
            Some((
                Code::NoPermit,
                &Why::NotShort(vec![ShortWhy::Count(3)]),
                false
            ))
        );
        // load が短い物の線以上なら、待てば流れる断り。
        let busy = decide_shot(
            NOW,
            &[],
            &two,
            &shot("member-a", f64::from(l.short_load)),
            &l,
        );
        assert_eq!(
            why(&busy),
            Some((Code::Busy, &Why::NotShort(vec![ShortWhy::Load]), false))
        );
        // 長さの覚えは見ない（前の撮りが長くても、初めてでも通る）。
        let long = [ended(
            past("r1", "member-a", SHOT, Mode::Short, 40),
            500.0,
            true,
        )];
        assert!(matches!(
            decide_shot(NOW, &[], &long, &shot("member-a", 3.0), &l),
            Verdict::Go { .. }
        ));
    }

    #[test]
    fn shot_outside_permit_waits_out_a_light_pair() {
        let l = lines();
        let permits = [light(1, "member-b", -5, 20), light(2, "member-c", -3, 30)];
        let verdict = decide_shot(NOW, &permits, &[], &shot("member-a", 3.0), &l);
        assert_eq!(
            why(&verdict),
            Some((
                Code::Busy,
                &Why::LightPair {
                    until: permits[0].until
                },
                false
            ))
        );
    }

    #[test]
    fn shot_in_permit_ignores_kinds_and_counts() {
        let l = lines();
        // 種の欄が cargo だけで、回数を使い切った割り当ての内でも、撮りは割り当ての内として通る（撮りは種に書かず、回数に数えない）。
        let mut own = held(1, "member-a", -5, 30);
        own.kinds = vec![Kind::Cargo];
        own.runs = Some(1);
        let mut used = ended(past("r1", "member-a", "cargo", Mode::Permit, 2), 5.0, true);
        used.permit = Some(1);
        let permits = [own];
        assert_eq!(
            decide_shot(NOW, &permits, &[used], &shot("member-a", 30.0), &l),
            Verdict::Go {
                mode: Mode::Permit,
                permit: Some(1),
                light: false,
                shaped: false,
                cap: None,
            }
        );
        // 割り当ての内でも、load が線以上なら始めない。
        let over = decide_shot(
            NOW,
            &permits,
            &[],
            &shot("member-a", f64::from(l.load_limit)),
            &l,
        );
        assert_eq!(why(&over), Some((Code::Busy, &Why::LoadLimit, false)));
        // 割り当ての内の撮りは、短い物の数を見ない。
        let shorts: Vec<Past> = (0..5)
            .map(|i| {
                ended(
                    past(&format!("s{i}"), "member-a", SHOT, Mode::Short, 1),
                    5.0,
                    true,
                )
            })
            .collect();
        assert!(matches!(
            decide_shot(NOW, &permits, &shorts, &shot("member-a", 3.0), &l),
            Verdict::Go { .. }
        ));
    }

    #[test]
    fn shot_in_permit_waits_for_a_held_over_permit() {
        let l = lines();
        let mut before = held(1, "member-b", -40, 30);
        before.held_until = Some(NOW / 1000 + 600);
        let permits = [before, held(2, "member-a", -5, 30)];
        let verdict = decide_shot(NOW, &permits, &[], &shot("member-a", 3.0), &l);
        assert_eq!(
            why(&verdict),
            Some((
                Code::Busy,
                &Why::HeldOver {
                    permit: 1,
                    until: NOW / 1000 + 600
                },
                true
            ))
        );
    }

    #[test]
    fn a_shot_in_a_pair_permit_is_light_even_before_the_partner_starts() {
        let l = lines();
        // 重ならない時に始めた撮りも、軽い撮りと記す（上限は軽い撮りの長さ・後の相手の Chrome の照らしに映る。review-11 の 2）。
        let permits = [named(1, "member-a", -5, 30), light(2, "member-b", 5, 30)];
        let verdict = decide_shot(NOW, &permits, &[], &shot("member-a", 3.0), &l);
        assert!(
            matches!(verdict, Verdict::Go { light: true, .. }),
            "{verdict:?}"
        );
    }

    #[test]
    fn shot_in_light_permit_runs_one_at_a_time() {
        let l = lines();
        let permits = [light(1, "member-a", -5, 20), light(2, "member-b", -3, 20)];
        // 起こせない形（裏で動き続ける Chrome）は流さない。
        let mut start = shot("member-a", 3.0);
        start.light_problem = Some("roster chrome start".to_owned());
        assert_eq!(
            why(&decide_shot(NOW, &permits, &[], &start, &l)),
            Some((
                Code::Spent,
                &Why::LightShape("roster chrome start".to_owned()),
                false
            ))
        );
        // 軽い割り当ての内の撮りが、ほかに流れていれば待たせる（相手の割り当ての撮りでも）。
        let mut other = past("r1", "member-b", SHOT, Mode::Permit, 1);
        other.permit = Some(2);
        other.light = true;
        assert_eq!(
            why(&decide_shot(
                NOW,
                &permits,
                std::slice::from_ref(&other),
                &shot("member-a", 3.0),
                &l
            )),
            Some((
                Code::Busy,
                &Why::BusyKind {
                    runs: vec!["r1".to_owned()],
                    pids: Vec::new()
                },
                true
            ))
        );
        // 終わった撮り・Chrome を起こさない回は待たせない（軽い割り当ての内でない撮りは、下の試験で待たせる）。
        let mut cargo = past("r4", "member-b", "cargo", Mode::Permit, 1);
        cargo.permit = Some(2);
        cargo.light = true;
        let quiet = [ended(other, 5.0, true), cargo];
        // 重なる間は、load が線以上なら待たせる。線より低ければ通る。
        assert_eq!(
            why(&decide_shot(
                NOW,
                &permits,
                &quiet,
                &shot("member-a", f64::from(l.light_load)),
                &l
            )),
            Some((Code::Busy, &Why::LightLoad { partner: 2 }, true))
        );
        assert_eq!(
            decide_shot(NOW, &permits, &quiet, &shot("member-a", 3.0), &l),
            Verdict::Go {
                mode: Mode::Permit,
                permit: Some(1),
                light: true,
                shaped: false,
                cap: None,
            }
        );
        // 重なっていなければ、重なる間の線は見ない（割り当ての内の線だけ）。
        assert!(matches!(
            decide_shot(
                NOW,
                &permits[..1],
                &[],
                &shot("member-a", f64::from(l.light_load)),
                &l
            ),
            Verdict::Go { .. }
        ));
    }

    /// Chrome を起こす回（撮りと playwright）は、種と割り当てをまたいで同時に 1 つ（0.5.0 のレビューの指摘 3）。
    #[test]
    fn shots_and_playwright_count_each_other_as_chrome() {
        let l = lines();
        let busy = |id: &str| {
            Some((
                Code::Busy,
                Why::BusyKind {
                    runs: vec![id.to_owned()],
                    pids: Vec::new(),
                },
                true,
            ))
        };
        let owned =
            |verdict: Verdict| why(&verdict).map(|(code, why, wait)| (code, why.clone(), wait));
        // cargo の軽い割り当ての内の撮りは、相手の playwright の軽い割り当ての回が流れていれば待つ。
        let mut cargo_slot = light(1, "member-a", -5, 20);
        cargo_slot.kinds = vec![Kind::Cargo];
        let mut pw_slot = light(2, "member-b", -3, 20);
        pw_slot.kinds = vec![Kind::Playwright];
        let permits = [cargo_slot, pw_slot];
        let mut pw = past("pw-1", "member-b", "playwright", Mode::Permit, 1);
        pw.permit = Some(2);
        pw.light = true;
        assert_eq!(
            owned(decide_shot(
                NOW,
                &permits,
                std::slice::from_ref(&pw),
                &shot("member-a", 3.0),
                &l
            )),
            busy("pw-1")
        );
        // 割り当ての外の撮り（短い物）も、playwright の回か、ほかの撮り（軽いかに依らず）が流れていれば待つ。
        let solo = [permits[1].clone()];
        assert_eq!(
            owned(decide_shot(
                NOW,
                &solo,
                std::slice::from_ref(&pw),
                &shot("member-c", 3.0),
                &l
            )),
            busy("pw-1")
        );
        let plain = past("s-1", "member-d", SHOT, Mode::Short, 1);
        assert_eq!(
            owned(decide_shot(
                NOW,
                &[],
                std::slice::from_ref(&plain),
                &shot("member-c", 3.0),
                &l
            )),
            busy("s-1")
        );
        // 重い割り当ての内の撮りも待つ。
        let heavy = [held(3, "member-a", -5, 30)];
        assert_eq!(
            owned(decide_shot(
                NOW,
                &heavy,
                std::slice::from_ref(&plain),
                &shot("member-a", 3.0),
                &l
            )),
            busy("s-1")
        );
        // 終わった回は待たせない。
        assert!(matches!(
            decide_shot(
                NOW,
                &[],
                &[ended(plain.clone(), 30.0, true)],
                &shot("member-c", 3.0),
                &l
            ),
            Verdict::Go {
                mode: Mode::Short,
                ..
            }
        ));
        // 逆の向き: playwright の回は、流れている撮りが在れば待つ（撮りの割り当てに依らず）。
        let mut cargo_shot = past("s-2", "member-a", SHOT, Mode::Permit, 1);
        cargo_shot.permit = Some(1);
        cargo_shot.light = true;
        // 重なる相手の回と同じ worktree なら別の断り（lightClash）になるので、別の worktree の撮りにする。
        cargo_shot.worktree = "/work/tree-b".to_owned();
        cargo_shot.real_worktree = "/work/tree-b".to_owned();
        let mut b = begin("member-b", Kind::Playwright);
        b.light_read = true;
        assert_eq!(
            owned(decide(
                NOW,
                &permits,
                std::slice::from_ref(&cargo_shot),
                &b,
                &l
            )),
            busy("s-2")
        );
        // 撮りが流れていなければ、playwright は今までどおり流れる。cargo の回は撮りを見ない。
        assert!(matches!(
            decide(NOW, &permits, &[], &b, &l),
            Verdict::Go { .. }
        ));
        // 名指しの割り当ての内の撮りも、playwright の回で待つ。
        let mut pair_slot = held(4, "member-e", -5, 30);
        pair_slot.pair = true;
        pair_slot.kinds = vec![Kind::Cargo];
        assert_eq!(
            owned(decide_shot(
                NOW,
                &[pair_slot],
                std::slice::from_ref(&pw),
                &shot("member-e", 3.0),
                &l
            )),
            busy("pw-1")
        );
        // 割り当ての外の playwright も、流れている撮りで待つ。
        let mut free = begin("member-f", Kind::Playwright);
        free.light_read = true;
        assert_eq!(
            owned(decide(NOW, &[], std::slice::from_ref(&plain), &free, &l)),
            busy("s-1")
        );
        let mut c = begin("member-a", Kind::Cargo);
        c.light_read = true;
        assert!(matches!(
            decide(NOW, &permits, std::slice::from_ref(&cargo_shot), &c, &l),
            Verdict::Go { .. }
        ));
    }

    #[test]
    fn own_permit_splits_by_kind() {
        let mut own = held(1, "member-a", -5, 30);
        own.kinds = vec![Kind::Cargo];
        let permits = [
            held(9, "member-b", -5, 30),
            own,
            held(2, "member-a", 40, 30),
        ];
        let id = |permit: Option<&Held>| permit.map(|permit| permit.id);
        let (slot, off) = own_permit(NOW, &permits, "member-a", Some(Kind::Cargo));
        assert_eq!((id(slot), id(off)), (Some(1), None));
        let (slot, off) = own_permit(NOW, &permits, "member-a", Some(Kind::Vitest));
        assert_eq!((id(slot), id(off)), (None, Some(1)));
        let (slot, off) = own_permit(NOW, &permits, "member-a", None);
        assert_eq!((id(slot), id(off)), (Some(1), None));
        let (slot, off) = own_permit(NOW, &permits, "member-c", None);
        assert_eq!((id(slot), id(off)), (None, None));
    }
}
