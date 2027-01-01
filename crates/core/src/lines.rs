//! 判じに使う線の値の組。
//!
//! 正は呼ぶ側（roster）の定数。resource-scheduler は受けた組を覚え、覚えた組と違う値の呼びを断る。

/// 線の値の組。どの値も 1 以上。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lines {
    /// 割り当ての長さの上限（分）。
    pub max_minutes: u32,
    /// 先の割り当ての始まりの上限（今からの時間）。
    pub max_ahead_hours: u32,
    /// 割り当ての内でも、1 分の load がこれ以上なら始めない。
    pub load_limit: u32,
    /// 短い物の 1 回の長さの上限（秒）。
    pub short_seconds: u32,
    /// 短い物を数える窓（分）。
    pub short_window_minutes: u32,
    /// 窓の内の短い物の回数の上限。
    pub short_count: u32,
    /// 短い物を流してよい load の上限（これ以上なら流さない）。
    pub short_load: u32,
    /// 手で流す同じ種の、同時の本数の上限。
    pub hand_limit: u32,
    /// 終わりの知らせの無い回を、流れていると読む長さ（分）。
    pub running_max_minutes: u32,
    /// 重ねてよい軽い割り当ての数。
    pub light_max: u32,
    /// 軽い割り当ての 2 つ目を置く時と、重なる間の各回の前の load の線（これ以上なら待つ）。
    pub light_load: u32,
    /// 重なる間に、後から始まった割り当ての回を止める load の線。
    pub light_stop_load: u32,
    /// 軽い割り当ての 1 回の長さの上限（秒）。
    pub light_run_seconds: u32,
    /// 回数の欄（runs・per30）の上限。
    pub max_runs: u32,
    /// per30 の窓（分）。
    pub per30_minutes: u32,
    /// Blender の 1 回の長さの上限（秒）。
    pub blender_run_seconds: u32,
    /// 名指しの割り当ての、重なる間に始めた回の長さの上限（分。local-91 の C）。
    pub pair_run_minutes: u32,
}

/// 名指しの割り当ての重なる間の回の上限（分）の既定。呼ぶ側の組にこの欄が無い時（前のバージョンの呼ぶ側）に使う。
pub const PAIR_RUN_MINUTES: u32 = 10;

impl Lines {
    /// 欄の名（API の字）と値の並び。
    pub fn fields(&self) -> [(&'static str, u32); 17] {
        [
            ("maxMinutes", self.max_minutes),
            ("maxAheadHours", self.max_ahead_hours),
            ("loadLimit", self.load_limit),
            ("shortSeconds", self.short_seconds),
            ("shortWindowMinutes", self.short_window_minutes),
            ("shortCount", self.short_count),
            ("shortLoad", self.short_load),
            ("handLimit", self.hand_limit),
            ("runningMaxMinutes", self.running_max_minutes),
            ("lightMax", self.light_max),
            ("lightLoad", self.light_load),
            ("lightStopLoad", self.light_stop_load),
            ("lightRunSeconds", self.light_run_seconds),
            ("maxRuns", self.max_runs),
            ("per30Minutes", self.per30_minutes),
            ("blenderRunSeconds", self.blender_run_seconds),
            ("pairRunMinutes", self.pair_run_minutes),
        ]
    }

    /// 0 の欄が在れば、その名。
    pub fn zero_field(&self) -> Option<&'static str> {
        self.fields()
            .into_iter()
            .find(|(_, value)| *value == 0)
            .map(|(name, _)| name)
    }

    /// `other` と値の違う欄の名。
    pub fn differing(&self, other: &Lines) -> Vec<&'static str> {
        self.fields()
            .into_iter()
            .zip(other.fields())
            .filter(|(mine, theirs)| mine.1 != theirs.1)
            .map(|(mine, _)| mine.0)
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 試験で使う組（今の roster の値）。
    pub(crate) fn lines() -> Lines {
        Lines {
            max_minutes: 60,
            max_ahead_hours: 24,
            load_limit: 50,
            short_seconds: 60,
            short_window_minutes: 30,
            short_count: 3,
            short_load: 20,
            hand_limit: 1,
            running_max_minutes: 90,
            light_max: 2,
            light_load: 20,
            light_stop_load: 40,
            light_run_seconds: 300,
            max_runs: 99,
            per30_minutes: 30,
            blender_run_seconds: 600,
            pair_run_minutes: 10,
        }
    }

    #[test]
    fn 違う欄の名を挙げる() {
        let a = lines();
        let mut b = lines();
        assert!(a.differing(&b).is_empty());
        b.load_limit = 60;
        b.per30_minutes = 15;
        assert_eq!(a.differing(&b), vec!["loadLimit", "per30Minutes"]);
    }

    #[test]
    fn 零の欄を見つける() {
        let mut a = lines();
        assert_eq!(a.zero_field(), None);
        a.light_max = 0;
        assert_eq!(a.zero_field(), Some("lightMax"));
    }
}
