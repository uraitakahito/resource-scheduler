//! 「今の状態」の操作: 計測から読んだ値と、その値が判じに使えるほど新しいか。
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use resource_scheduler_core::freshness::Freshness;
use resource_scheduler_core::state::{Complete, sources, usable};
use resource_scheduler_sdk::error::GetStateError;
use resource_scheduler_sdk::input::GetStateInput;
use resource_scheduler_sdk::model::{NamedCores, Source, SourceStatus};
use resource_scheduler_sdk::output::GetStateOutput;

use crate::metrics::{Metrics, Reading};

pub async fn get_state(
    metrics: Arc<Metrics>,
    _input: GetStateInput,
) -> Result<GetStateOutput, GetStateError> {
    let reading = metrics.read().await;
    Ok(output(SystemTime::now(), reading))
}

/// 読んだ値を、時刻 `now` で見た答えにする。
pub fn output(now: SystemTime, reading: Reading) -> GetStateOutput {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let seen = sources(secs, reading.sampled_at);
    let cores = reading.cores.and_then(whole);
    let memory_pressure = reading.memory_pressure.and_then(whole);
    let complete = Complete {
        asked: reading.fail.is_none(),
        values: reading.load1.is_some()
            && cores.is_some()
            && reading.used_cores.is_some()
            && memory_pressure.is_some(),
    };
    GetStateOutput {
        now: aws_smithy_types::DateTime::from(now),
        usable: usable(&seen, complete),
        sources: seen
            .all()
            .into_iter()
            .map(|(name, freshness)| source(name, freshness))
            .collect(),
        load1: reading.load1,
        cores,
        used_cores: reading.used_cores,
        memory_pressure,
        containers: named(reading.containers),
        processes: named(reading.processes),
        metrics_error: reading.fail.map(|why| why.key().to_owned()),
    }
}

fn source(name: &str, freshness: Freshness) -> Source {
    let (status, seconds) = match freshness {
        Freshness::Fresh { age_secs } => (SourceStatus::Fresh, Some(age_secs)),
        Freshness::Stale { age_secs } => (SourceStatus::Stale, Some(age_secs)),
        Freshness::Future { ahead_secs } => (SourceStatus::Future, Some(ahead_secs)),
        Freshness::Missing => (SourceStatus::Missing, None),
    };
    Source {
        name: name.to_owned(),
        status,
        seconds: seconds.map(|s| i64::try_from(s).unwrap_or(i64::MAX)),
    }
}

fn named(items: Vec<(String, f64)>) -> Vec<NamedCores> {
    items
        .into_iter()
        .map(|(name, cores)| NamedCores { name, cores })
        .collect()
}

/// 数える値（コアの数・段）を整数にする。小数のある値・範囲の外の値は無いと見る。
fn whole(value: f64) -> Option<i32> {
    if value.fract() != 0.0 || !(0.0..=f64::from(i32::MAX)).contains(&value) {
        return None;
    }
    // 上で範囲と小数を見たので、切り詰めは起きない。
    #[allow(clippy::cast_possible_truncation)]
    Some(value as i32)
}
