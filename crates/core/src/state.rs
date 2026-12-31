//! 計測の値が、判じに使えるほど新しいかを、値の出どころごとに見る。
//!
//! 出どころは 4 つ: host の値（load・コア）の標本と、container・memory pressure・process を取る部ごとの最後に取れた時刻。
//! どれか 1 つでも使えなければ、全体も使えない（自動の割り当てを出さない側に倒す）。
use crate::freshness::{self, Freshness};

/// 値がこの秒より古ければ、判じに使わない。
pub const MAX_AGE_SECS: u64 = 90;

/// 時計のずれとして許す秒（標本の時刻が、今よりこの秒まで先でもよい）。
pub const SKEW_SECS: u64 = 5;

/// 出どころごとの、最後に取れた時刻（Unix の秒。小数あり）。取れなければ `None`。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SampledAt {
    pub host: Option<f64>,
    pub container: Option<f64>,
    pub pressure: Option<f64>,
    pub process: Option<f64>,
}

/// 出どころごとの新しさ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sources {
    pub host: Freshness,
    pub container: Freshness,
    pub pressure: Freshness,
    pub process: Freshness,
}

impl Sources {
    /// 名と新しさの並び（答えに出す順）。
    pub fn all(&self) -> [(&'static str, Freshness); 4] {
        [
            ("host", self.host),
            ("container", self.container),
            ("pressure", self.pressure),
            ("process", self.process),
        ]
    }

    /// 全ての出どころが、判じに使えるほど新しいか。
    pub fn fresh(&self) -> bool {
        freshness::worst(&self.all().map(|(_, f)| f)).is_usable()
    }
}

/// 判じに使う値が揃っているか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Complete {
    /// 計測への問いが、全て答えられた。
    pub asked: bool,
    /// 判じに使う値（load・コアの数・使っているコアの数・memory pressure）が、全て在る。
    pub values: bool,
}

/// 今の状態を判じに使ってよいか: 全ての出どころが新しく、全ての問いが答えられ、判じに使う値が全て在る時だけ。
///
/// 時刻だけが新しく値が欠けた状態（問いの一部が落ちた・値の系列が空）を「空いている」と読まないため。
pub fn usable(sources: &Sources, complete: Complete) -> bool {
    sources.fresh() && complete.asked && complete.values
}

/// 今の時刻 `now`（Unix の秒。小数あり）で、出どころごとの新しさを見る。
///
/// 小数は古い側に倒す: 今は切り上げ、取れた時刻は切り捨てる（90.9 秒たった値を、90 秒と読まない）。
/// 数でない値・負の値は、取れていないと見る。
pub fn sources(now: f64, at: SampledAt) -> Sources {
    let now = ceil_secs(now).unwrap_or(0);
    let read = |sampled: Option<f64>| {
        freshness::read(now, sampled.and_then(floor_secs), MAX_AGE_SECS, SKEW_SECS)
    };
    Sources {
        host: read(at.host),
        container: read(at.container),
        pressure: read(at.pressure),
        process: read(at.process),
    }
}

fn floor_secs(secs: f64) -> Option<u64> {
    whole(secs.floor())
}

fn ceil_secs(secs: f64) -> Option<u64> {
    whole(secs.ceil())
}

/// 小数の無い、負でない有限の数を整数にする。
fn whole(secs: f64) -> Option<u64> {
    if !secs.is_finite() || secs < 0.0 || secs > 9.0e15 {
        return None;
    }
    // 上で範囲を見たので、切り詰めも符号の落ちも起きない。
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(secs as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_at(at: f64) -> SampledAt {
        SampledAt {
            host: Some(at),
            container: Some(at),
            pressure: Some(at),
            process: Some(at),
        }
    }

    #[test]
    fn 全てが新しければ使える() {
        let s = sources(1000.0, all_at(990.0));
        assert!(s.fresh());
        assert_eq!(s.host, Freshness::Fresh { age_secs: 10 });
    }

    #[test]
    fn ちょうど九十秒は使え_九十一秒は使えない() {
        assert!(sources(1090.0, all_at(1000.0)).fresh());
        assert!(!sources(1091.0, all_at(1000.0)).fresh());
    }

    #[test]
    fn 小数は古い側に倒す() {
        // 90.9 秒たった値: 今を切り上げ、取れた時刻を切り捨てるので、91 秒以上と読む。
        let s = sources(1090.9, all_at(1000.0));
        assert_eq!(s.host, Freshness::Stale { age_secs: 91 });
        // 取れた時刻の小数も切り捨てる（1000.9 は 1000 と読む）。
        let s = sources(1091.0, all_at(1000.9));
        assert_eq!(s.host, Freshness::Stale { age_secs: 91 });
    }

    #[test]
    fn memory_pressure_だけが古くても全体は使えない() {
        let mut at = all_at(1000.0);
        at.pressure = Some(800.0);
        let s = sources(1010.0, at);
        assert!(s.host.is_usable());
        assert_eq!(s.pressure, Freshness::Stale { age_secs: 210 });
        assert!(!s.fresh());
    }

    #[test]
    fn 取れていない出どころが一つでもあれば使えない() {
        let mut at = all_at(1000.0);
        at.container = None;
        let s = sources(1010.0, at);
        assert_eq!(s.container, Freshness::Missing);
        assert!(!s.fresh());
    }

    #[test]
    fn 数でない時刻と負の時刻は取れていないと見る() {
        let mut at = all_at(1000.0);
        at.host = Some(f64::NAN);
        at.process = Some(-1.0);
        let s = sources(1010.0, at);
        assert_eq!(s.host, Freshness::Missing);
        assert_eq!(s.process, Freshness::Missing);
    }

    #[test]
    fn 新しくても_問いが落ちたか値が欠ければ使えない() {
        let s = sources(1000.0, all_at(990.0));
        let ok = Complete {
            asked: true,
            values: true,
        };
        assert!(usable(&s, ok));
        assert!(!usable(&s, Complete { asked: false, ..ok }));
        assert!(!usable(
            &s,
            Complete {
                values: false,
                ..ok
            }
        ));
        assert!(!usable(&sources(2000.0, all_at(990.0)), ok));
    }

    #[test]
    fn 時計のずれの内の先の時刻は使え_越えたら使えない() {
        assert!(sources(1000.0, all_at(1005.0)).fresh());
        assert!(!sources(1000.0, all_at(1006.0)).fresh());
    }
}
