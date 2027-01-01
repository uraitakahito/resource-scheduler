//! 頼みの列: 頼み（割り当てがほしいという申し出）を、自動で割り当ててよいかの判じ。
//!
//! - 環境の受け持ちが承認した範囲（[`Scope`]）の内の頼みだけを、自動で割り当てる。範囲の外は、受け持ちの判じに回す。
//! - 列は頼んだ順。自動で割り当てるのは列の頭だけ。受け持ちの判じを待つ頼み（範囲の外）は、列の頭の数えに
//!   入れない（待っているのは CPU でなく判じ。受け持ちが先の割り当てを置けば、その時刻は後の頼みに渡らない）。
//! - 自動を止めている間・見回りが固まっている間・計測の値が古い間・load が範囲の線以上の間は、自動では割り当てない。
//! - 割り当てを置いてよいか（重なり）は、[`crate::permit::place`] が判じる。ここは、その前の門。
//! - 聞きに来なくなった頼みは、列から外す（[`Scope::waits_until_ms`]）。
use crate::permit::Kind;

/// 自動で割り当ててよい範囲（環境の受け持ちが置く）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    /// 自動で割り当ててよい種（軽い割り当ての種）。
    pub kinds: Vec<Kind>,
    /// 1 つの割り当ての長さの上限（分）。
    pub max_minutes: u32,
    /// 割り当ての内の回数の上限。
    pub max_runs: u32,
    /// 30 分の内の回数の上限。
    pub max_per30: u32,
    /// 割り当てる時の 1 分の load の線（これ以上なら割り当てない）。
    pub load_below: u32,
    /// 頼んだ者が聞き直しに来る間隔の上限（秒）。これだけ聞きに来ない頼みは、列から外す。
    pub poll_seconds: u32,
    /// 環境の受け持ちの判じを待つ頼みを、列に残す長さ（分。頼んだ者は、その間は聞きに来ない）。
    pub keeper_wait_minutes: u32,
}

impl Scope {
    /// 初めの値（環境の受け持ちの答え）: 軽い割り当ての種・20 分・5 回・30 分に 5 回・load 20 未満。
    /// 聞き直しは 30 秒、受け持ちの判じを待つ頼みは 30 分。
    pub fn initial() -> Scope {
        Scope {
            kinds: vec![Kind::Cargo, Kind::Vitest, Kind::Playwright],
            max_minutes: 20,
            max_runs: 5,
            max_per30: 5,
            load_below: 20,
            poll_seconds: 30,
            keeper_wait_minutes: 30,
        }
    }

    /// 範囲として置いてよい値か: 種は軽い割り当ての種だけで 1 つ以上、数は全て 1 以上。
    pub fn check(&self) -> Result<(), String> {
        if self.kinds.is_empty() || self.kinds.iter().any(|kind| !kind.is_light()) {
            return Err(
                "kinds は、軽い割り当ての種（cargo・vitest・playwright・shot）を 1 つ以上"
                    .to_owned(),
            );
        }
        let counts = [
            ("maxMinutes", self.max_minutes),
            ("maxRuns", self.max_runs),
            ("maxPer30", self.max_per30),
            ("loadBelow", self.load_below),
            ("pollSeconds", self.poll_seconds),
            ("keeperWaitMinutes", self.keeper_wait_minutes),
        ];
        match counts.iter().find(|(_, value)| *value == 0) {
            Some((name, _)) => Err(format!("{name} は 1 以上")),
            None => Ok(()),
        }
    }

    /// 最後に聞きに来た時刻 `seen_ms` の頼みを、列に残す終わり（これ以後は外す）。
    /// `keeper` は、環境の受け持ちの判じを待つ頼みか。
    pub fn waits_until_ms(&self, keeper: bool, seen_ms: i64) -> i64 {
        let wait = if keeper {
            i64::from(self.keeper_wait_minutes) * 60_000
        } else {
            i64::from(self.poll_seconds) * 1000
        };
        seen_ms + wait
    }
}

/// 頼みの中身のうち、範囲に照らす欄。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    /// 軽い割り当てで流せる形だと、呼ぶ側が命令の字から確かめた。
    pub light: bool,
    pub kinds: Vec<Kind>,
    pub minutes: i64,
    pub runs: Option<i64>,
    pub per30: Option<i64>,
}

/// 範囲の外になる訳。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outside {
    /// 軽い割り当てで流せる形でない。
    NotLight,
    /// 種が無いか、範囲の種でない物が在る。
    Kind,
    /// 長さが範囲の上限を越える。
    Minutes,
    /// 回数が範囲の上限を越える。
    Runs,
    /// 30 分の回数が範囲の上限を越える。
    Per30,
}

/// 頼みが範囲の外になる訳（空なら範囲の内）。
pub fn outside(scope: &Scope, wanted: &Wanted) -> Vec<Outside> {
    let mut whys = Vec::new();
    if !wanted.light {
        whys.push(Outside::NotLight);
    }
    if wanted.kinds.is_empty() || wanted.kinds.iter().any(|kind| !scope.kinds.contains(kind)) {
        whys.push(Outside::Kind);
    }
    if wanted.minutes > i64::from(scope.max_minutes) {
        whys.push(Outside::Minutes);
    }
    if wanted
        .runs
        .is_some_and(|runs| runs > i64::from(scope.max_runs))
    {
        whys.push(Outside::Runs);
    }
    if wanted
        .per30
        .is_some_and(|per30| per30 > i64::from(scope.max_per30))
    {
        whys.push(Outside::Per30);
    }
    whys
}

/// 自動で置く割り当ての回数の欄: 頼みに無ければ範囲の上限。30 分の回数は、回数以下にする。
pub fn granted_counts(scope: &Scope, wanted: &Wanted) -> (i64, i64) {
    let runs = wanted.runs.unwrap_or(i64::from(scope.max_runs));
    let per30 = wanted.per30.unwrap_or(i64::from(scope.max_per30)).min(runs);
    (runs, per30)
}

/// 判じの時の環境。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Env {
    /// 自動を効かせているか（既定は止めたまま）。
    pub auto: bool,
    /// サービスの見回りが新しいか（固まっていないか）。
    pub patrol: bool,
    /// 計測の値が判じに使えるか（新しく、欠けが無い）。
    pub usable: bool,
    /// 計測の 1 分の load（使える時）。
    pub load1: Option<f64>,
}

/// 自動では今割り当てない訳。
#[derive(Clone, Debug, PartialEq)]
pub enum Hold {
    /// 範囲の外。環境の受け持ちの判じが要る。
    Outside(Vec<Outside>),
    /// 自動を止めている。環境の受け持ちの判じが要る。
    AutoOff,
    /// サービスの見回りが固まっている。環境の受け持ちの判じが要る。
    PatrolStale,
    /// 列の前に、待っている頼みが在る（`ahead` 個）。
    NotHead { ahead: usize },
    /// 計測の値が古いか欠けている。
    Metrics,
    /// load が範囲の線以上。
    Load,
}

impl Hold {
    /// 環境の受け持ちの判じに回す訳か（待っても、自動では割り当たらない）。
    pub fn needs_keeper(&self) -> bool {
        matches!(self, Hold::Outside(_) | Hold::AutoOff | Hold::PatrolStale)
    }
}

/// 頼みを、今、自動で割り当てに進めてよいか。`ahead` は、列の前で待っている頼みの数
/// （環境の受け持ちの判じを待つ頼みは、数えない。待っているのは CPU でなく判じなので、列を止めない）。
/// 通れば（`None`）、続けて [`crate::permit::place`] で重なりを判じる。
pub fn gate(scope: &Scope, wanted: &Wanted, ahead: usize, env: &Env) -> Option<Hold> {
    let whys = outside(scope, wanted);
    if !whys.is_empty() {
        return Some(Hold::Outside(whys));
    }
    if !env.auto {
        return Some(Hold::AutoOff);
    }
    if !env.patrol {
        return Some(Hold::PatrolStale);
    }
    if ahead > 0 {
        return Some(Hold::NotHead { ahead });
    }
    let Some(load1) = env.load1.filter(|_| env.usable) else {
        return Some(Hold::Metrics);
    };
    if load1 >= f64::from(scope.load_below) {
        return Some(Hold::Load);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted() -> Wanted {
        Wanted {
            light: true,
            kinds: vec![Kind::Cargo],
            minutes: 20,
            runs: Some(5),
            per30: None,
        }
    }

    fn env() -> Env {
        Env {
            auto: true,
            patrol: true,
            usable: true,
            load1: Some(3.0),
        }
    }

    #[test]
    fn 範囲の内で列の頭で_load_が低ければ_自動で進める() {
        assert_eq!(gate(&Scope::initial(), &wanted(), 0, &env()), None);
    }

    #[test]
    fn 範囲の外は_訳を全て挙げて受け持ちの判じに回す() {
        let scope = Scope::initial();
        let mut w = wanted();
        w.light = false;
        w.kinds = vec![Kind::Cargo, Kind::Image];
        w.minutes = 21;
        w.runs = Some(6);
        w.per30 = Some(6);
        let hold = gate(&scope, &w, 0, &env()).expect("止める");
        assert_eq!(
            hold,
            Hold::Outside(vec![
                Outside::NotLight,
                Outside::Kind,
                Outside::Minutes,
                Outside::Runs,
                Outside::Per30
            ])
        );
        assert!(hold.needs_keeper());
        // 種の無い頼みも外。上限ちょうどは内。
        let mut none = wanted();
        none.kinds.clear();
        assert_eq!(outside(&scope, &none), vec![Outside::Kind]);
        assert!(outside(&scope, &wanted()).is_empty());
    }

    #[test]
    fn 自動を止めている間は_範囲の内でも受け持ちの判じに回す() {
        let mut e = env();
        e.auto = false;
        let hold = gate(&Scope::initial(), &wanted(), 0, &e).expect("止める");
        assert_eq!(hold, Hold::AutoOff);
        assert!(hold.needs_keeper());
    }

    #[test]
    fn 見回りが固まっている間は_範囲の内でも受け持ちの判じに回す() {
        let mut e = env();
        e.patrol = false;
        let hold = gate(&Scope::initial(), &wanted(), 0, &e).expect("止める");
        assert_eq!(hold, Hold::PatrolStale);
        assert!(hold.needs_keeper());
        // 自動を止めていれば、そちらを訳にする。
        e.auto = false;
        assert_eq!(
            gate(&Scope::initial(), &wanted(), 0, &e),
            Some(Hold::AutoOff)
        );
    }

    #[test]
    fn 列の頭でなければ待つ_追い越さない() {
        let hold = gate(&Scope::initial(), &wanted(), 2, &env()).expect("止める");
        assert_eq!(hold, Hold::NotHead { ahead: 2 });
        assert!(!hold.needs_keeper());
    }

    #[test]
    fn 計測の値が古いか欠けていれば_自動では割り当てない() {
        let mut stale = env();
        stale.usable = false;
        assert_eq!(
            gate(&Scope::initial(), &wanted(), 0, &stale),
            Some(Hold::Metrics)
        );
        let mut missing = env();
        missing.load1 = None;
        assert_eq!(
            gate(&Scope::initial(), &wanted(), 0, &missing),
            Some(Hold::Metrics)
        );
    }

    #[test]
    fn load_が範囲の線以上なら待つ() {
        let mut e = env();
        e.load1 = Some(20.0);
        assert_eq!(gate(&Scope::initial(), &wanted(), 0, &e), Some(Hold::Load));
        e.load1 = Some(19.9);
        assert_eq!(gate(&Scope::initial(), &wanted(), 0, &e), None);
    }

    #[test]
    fn 聞きに来ない頼みは_三十秒で外す_受け持ちの判じを待つ頼みは三十分() {
        let scope = Scope::initial();
        assert_eq!(scope.waits_until_ms(false, 1_000), 31_000);
        assert_eq!(scope.waits_until_ms(true, 1_000), 1_801_000);
    }

    #[test]
    fn 範囲に置けるのは_軽い割り当ての種と_一以上の数だけ() {
        assert_eq!(Scope::initial().check(), Ok(()));
        let mut heavy = Scope::initial();
        heavy.kinds.push(Kind::Image);
        assert!(heavy.check().is_err());
        let mut none = Scope::initial();
        none.kinds.clear();
        assert!(none.check().is_err());
        let mut zero = Scope::initial();
        zero.poll_seconds = 0;
        assert_eq!(zero.check(), Err("pollSeconds は 1 以上".to_owned()));
    }

    #[test]
    fn 自動で置く回数は_頼みに無ければ範囲の上限() {
        let scope = Scope::initial();
        let mut w = wanted();
        w.runs = None;
        assert_eq!(granted_counts(&scope, &w), (5, 5));
        w.runs = Some(3);
        assert_eq!(granted_counts(&scope, &w), (3, 3));
        w.per30 = Some(2);
        assert_eq!(granted_counts(&scope, &w), (3, 2));
    }
}
