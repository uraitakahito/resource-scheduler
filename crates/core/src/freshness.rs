//! 測った値の新しさ。
//!
//! host の計測（Prometheus）の値は、取れた時刻と一緒に届く。取れてから時間がたった値や、
//! 時計のずれで先の時刻が付いた値では判じない。使えない時は、呼ぶ側が「新しい割り当てを自動で出さない」に倒す。

/// 値が使えるかの読み。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// 使える。`age_secs` は、取れてからの秒。
    Fresh { age_secs: u64 },
    /// 古い（`age_secs` が上限を越えた）。
    Stale { age_secs: u64 },
    /// 取れた時刻が今より先（時計のずれ）。`ahead_secs` は、先に進んでいる秒。
    Future { ahead_secs: u64 },
    /// 1 度も取れていない。
    Missing,
}

impl Freshness {
    /// 判じに使ってよいか。
    #[must_use]
    pub fn is_usable(self) -> bool {
        matches!(self, Self::Fresh { .. })
    }
}

/// 取れた時刻（Unix の秒）と今（Unix の秒）から、値が使えるかを読む。
///
/// - `sampled_at` が無ければ [`Freshness::Missing`]。
/// - 取れてからの秒が `max_age_secs` 以下なら [`Freshness::Fresh`]（ちょうど上限は使える）。
/// - 今より先の時刻は、`skew_secs` までなら取れたばかり（0 秒）とみなし、越えたら [`Freshness::Future`]。
#[must_use]
pub fn read(now: u64, sampled_at: Option<u64>, max_age_secs: u64, skew_secs: u64) -> Freshness {
    let Some(at) = sampled_at else {
        return Freshness::Missing;
    };
    if at > now {
        let ahead_secs = at - now;
        return if ahead_secs <= skew_secs {
            Freshness::Fresh { age_secs: 0 }
        } else {
            Freshness::Future { ahead_secs }
        };
    }
    let age_secs = now - at;
    if age_secs <= max_age_secs {
        Freshness::Fresh { age_secs }
    } else {
        Freshness::Stale { age_secs }
    }
}

/// いくつかの値のうち、いちばん悪い読みを返す（1 つでも使えなければ、全体が使えない）。
///
/// 悪い順は Missing・Future・Stale・Fresh。同じ種なら、秒の大きい方。空なら [`Freshness::Missing`]。
#[must_use]
pub fn worst(items: &[Freshness]) -> Freshness {
    fn rank(f: Freshness) -> (u8, u64) {
        match f {
            Freshness::Missing => (3, 0),
            Freshness::Future { ahead_secs } => (2, ahead_secs),
            Freshness::Stale { age_secs } => (1, age_secs),
            Freshness::Fresh { age_secs } => (0, age_secs),
        }
    }
    items
        .iter()
        .copied()
        .max_by_key(|f| rank(*f))
        .unwrap_or(Freshness::Missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: u64 = 90;
    const SKEW: u64 = 5;

    #[test]
    fn 取れていない値は使えない() {
        let got = read(1_000, None, MAX, SKEW);
        assert_eq!(got, Freshness::Missing);
        assert!(!got.is_usable());
    }

    #[test]
    fn 上限の内は使え_ちょうど上限も使える() {
        assert_eq!(
            read(1_000, Some(1_000), MAX, SKEW),
            Freshness::Fresh { age_secs: 0 }
        );
        assert_eq!(
            read(1_000, Some(910), MAX, SKEW),
            Freshness::Fresh { age_secs: 90 }
        );
        assert!(read(1_000, Some(910), MAX, SKEW).is_usable());
    }

    #[test]
    fn 上限を_1_秒越えたら古い() {
        let got = read(1_000, Some(909), MAX, SKEW);
        assert_eq!(got, Freshness::Stale { age_secs: 91 });
        assert!(!got.is_usable());
    }

    #[test]
    fn 少し先の時刻は取れたばかりとみなす() {
        assert_eq!(
            read(1_000, Some(1_005), MAX, SKEW),
            Freshness::Fresh { age_secs: 0 }
        );
    }

    #[test]
    fn ずれの上限を越えて先の時刻は使えない() {
        let got = read(1_000, Some(1_006), MAX, SKEW);
        assert_eq!(got, Freshness::Future { ahead_secs: 6 });
        assert!(!got.is_usable());
    }

    #[test]
    fn 今が_0_でも桁あふれしない() {
        assert_eq!(
            read(0, Some(0), MAX, SKEW),
            Freshness::Fresh { age_secs: 0 }
        );
        assert_eq!(
            read(0, Some(u64::MAX), MAX, SKEW),
            Freshness::Future {
                ahead_secs: u64::MAX
            }
        );
        assert_eq!(
            read(u64::MAX, Some(0), MAX, SKEW),
            Freshness::Stale { age_secs: u64::MAX }
        );
    }

    #[test]
    fn いちばん悪い読みを返す() {
        let fresh = Freshness::Fresh { age_secs: 10 };
        let older = Freshness::Fresh { age_secs: 40 };
        let stale = Freshness::Stale { age_secs: 120 };
        let future = Freshness::Future { ahead_secs: 30 };
        assert_eq!(worst(&[fresh, older]), older);
        assert_eq!(worst(&[fresh, stale, older]), stale);
        assert_eq!(worst(&[stale, future]), future);
        assert_eq!(
            worst(&[future, Freshness::Missing, stale]),
            Freshness::Missing
        );
    }

    #[test]
    fn 値が_1_つも無ければ取れていないと読む() {
        assert_eq!(worst(&[]), Freshness::Missing);
    }
}
