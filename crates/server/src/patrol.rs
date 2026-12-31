//! 見回り: サービスの中で 15 秒ごとに回る片付け。
//!
//! 書く操作が来なくても、次を進める（どれも、書く操作が頭でしている片付けと同じ物。見回りは、それを周期でも回す）:
//!
//! - 回の長さの上限を越えた回の知らせを控える（[`notices::sweep`]）。
//! - 聞きに来なくなった頼みを列から外し、受け取りの印の無い自動の割り当てを取り消す（[`queue::sweep`]）。
//! - 心拍が切れた回に「分からない」の印を付け、知らせを控える（[`runs::mark_unknown`]）。
//!
//! 「手の道の間」は、何も書かない。済んだ時刻（見回りの心拍）は [`Patrol`] に持ち、healthz と、頼みの門が読む。
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use resource_scheduler_core::patrol::{EVERY_SECS, fresh};
use tokio::time::MissedTickBehavior;

use crate::db::{self, Db};
use crate::errors::Failure;
use crate::{lines, mode, notices, queue, runs};

/// 見回りの心拍。
#[derive(Debug)]
pub struct Patrol {
    /// サービスが起きた時刻（Unix のミリ秒）。
    up_ms: i64,
    /// 最後に済んだ見回りの時刻（Unix のミリ秒）。1 度も済んでいなければ 0。
    done_ms: AtomicI64,
}

impl Patrol {
    /// `up_ms` に起きたサービスの見回り。
    pub fn new(up_ms: i64) -> Patrol {
        Patrol {
            up_ms,
            done_ms: AtomicI64::new(0),
        }
    }

    /// 今起きたサービスの見回り。
    pub fn starting() -> Patrol {
        Patrol::new(db::now_millis())
    }

    /// 最後に済んだ見回りの時刻（Unix のミリ秒）。
    pub fn done_ms(&self) -> Option<i64> {
        Some(self.done_ms.load(Ordering::Relaxed)).filter(|ms| *ms > 0)
    }

    /// 見回りが新しいか（固まっていないか）。1 度も済んでいない間は、起きた時刻から数える。
    pub fn fresh(&self, now_ms: i64) -> bool {
        fresh(now_ms, self.done_ms().unwrap_or(self.up_ms))
    }
}

/// 見回り 1 回でした事。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// 「手の道の間」なので、何も書かなかった。
    pub manual: bool,
    /// 控えた「回の長さの上限を越えた」知らせの数。
    pub over_cap: usize,
    /// 「分からない」の印を付けた回の数。
    pub unknown: usize,
}

/// 見回りが済まなかった（訳は記録に書いてある）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failed;

/// 見回りを 1 回する。済めば、心拍を `now_ms` に進める。
pub async fn once(db: &Db, patrol: &Patrol, now_ms: i64) -> Result<Swept, Failed> {
    match sweep(db, patrol, now_ms).await {
        Ok(swept) => {
            patrol.done_ms.store(now_ms, Ordering::Relaxed);
            Ok(swept)
        }
        Err(failure) => {
            tracing::warn!(?failure, "見回りが済まなかった");
            Err(Failed)
        }
    }
}

async fn sweep(db: &Db, patrol: &Patrol, now_ms: i64) -> Result<Swept, Failure> {
    const OP: &str = "patrol";
    let mut tx = db.write().begin().await.map_err(|e| Failure::db(OP, e))?;
    if mode::is_manual(&mut *tx, OP).await? {
        return Ok(Swept {
            manual: true,
            ..Swept::default()
        });
    }
    // 線の値の組をまだ覚えていなければ（誰も書く操作を呼んでいない）、上限を越えた回も無い。
    let over_cap = match lines::stored(&mut *tx, OP).await? {
        Some(lines) => notices::sweep(&mut tx, now_ms, &lines, OP).await?,
        None => 0,
    };
    queue::sweep(&mut tx, now_ms, OP).await?;
    // 心拍の欠けを数え始める時刻: 起きた時刻と、「手の道の間」を最後に外した時刻の、後の方
    // （手の道の間は心拍を受けないので、その間の欠けを数えない）。
    let since_ms = mode::off_ms(&mut tx, OP)
        .await?
        .map_or(patrol.up_ms, |off| off.max(patrol.up_ms));
    let unknown = runs::mark_unknown(&mut tx, now_ms, since_ms, OP).await?;
    tx.commit().await.map_err(|e| Failure::db(OP, e))?;
    Ok(Swept {
        manual: false,
        over_cap,
        unknown,
    })
}

/// 見回りを回し続ける（1 回目は、すぐ）。止めるのは、呼ぶ側が task を落とす時。
pub async fn run(db: Arc<Db>, patrol: Arc<Patrol>) {
    let mut every = tokio::time::interval(Duration::from_secs(EVERY_SECS));
    // 遅れた分を詰めて回さない（DB が混んでいた後に、続けて何度も回さない）。
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        // 済まなかった訳は once が記録に書く。次の回で、また試す。
        let _ = once(&db, &patrol, db::now_millis()).await;
    }
}
