//! 見回り（サービスの中で周期に回る片付け）の境の値と、心拍の読み。
//!
//! 値は、環境の受け持ちの答え: 見回りは 15 秒ごと。見回りの心拍が 60 秒より古ければ、見回りが固まっていると見る。
//! 回の心拍は 60 秒ごとに届く約束で、続けて 3 度（180 秒）欠けたら「分からない」と見る。サービスが止まっていた間と、
//! 起きた後の 30 秒の欠けは数えない（「手の道の間」も、心拍を受けないので同じ: 外した後の 30 秒まで数えない）。

/// 見回りの間隔（秒）。
pub const EVERY_SECS: u64 = 15;

/// 見回りの心拍が、これより古ければ固まっていると見る（ミリ秒）。
pub const STALE_MS: i64 = 60_000;

/// 回の心拍が、これだけ届かなければ「分からない」と見る（ミリ秒。60 秒ごとの心拍の 3 度分）。
pub const BEAT_LOST_MS: i64 = 180_000;

/// サービスが起きた後、回の心拍の欠けを数えない長さ（ミリ秒）。
pub const UP_GRACE_MS: i64 = 30_000;

/// 見回りが新しいか。`last_ms` は、最後に済んだ見回りの時刻（1 度も済んでいなければ、サービスが起きた時刻）。
pub fn fresh(now_ms: i64, last_ms: i64) -> bool {
    now_ms - last_ms <= STALE_MS
}

/// 回の心拍が切れたと見るか。`last_ms` は最後の心拍（無ければ回の始まり）、`since_ms` は心拍を受け始めた時刻
/// （サービスが起きた時刻と、「手の道の間」を最後に外した時刻の、後の方）。
/// その前の欠けと、その後の [`UP_GRACE_MS`] の欠けは数えない。
pub fn beat_lost(now_ms: i64, last_ms: i64, since_ms: i64) -> bool {
    now_ms - last_ms.max(since_ms + UP_GRACE_MS) >= BEAT_LOST_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000_000;

    #[test]
    fn 見回りは六十秒まで新しい() {
        assert!(fresh(NOW, NOW));
        assert!(fresh(NOW, NOW - 60_000));
        assert!(!fresh(NOW, NOW - 60_001));
    }

    #[test]
    fn 心拍は百八十秒欠けたら切れと見る() {
        let up = NOW - 3_600_000;
        assert!(!beat_lost(NOW, NOW - 179_999, up));
        assert!(beat_lost(NOW, NOW - 180_000, up));
    }

    #[test]
    fn 止まっていた間と起きた後の三十秒の欠けは数えない() {
        // 心拍は 10 分前が最後。サービスは 3 分前に起きた: 起きた後の 30 秒を除くと、欠けは 150 秒。
        let last = NOW - 600_000;
        assert!(!beat_lost(NOW, last, NOW - 180_000));
        assert!(!beat_lost(NOW, last, NOW - 209_999));
        assert!(beat_lost(NOW, last, NOW - 210_000));
    }
}
