//! 計測（machine-metrics の Prometheus）を読む所。
//!
//! - 使う道は、HTTP API の `GET /api/v1/query`（今の値）だけ。書く道（`/api/v1/write`）は叩かない。
//! - 送る問いの字（PromQL）は、[`resource_scheduler_core::asks`] の表の定数だけ。呼びの引数から組まない。
//! - 待つのは、全ての問いを合わせて [`TIMEOUT`]。送り直さない。接続は使い回さない。
//! - 聞けなかった訳の詳しい字は記録に書き、答えには訳の鍵だけを出す。計測の答えの本文の字は記録に出さない。
use std::collections::BTreeMap;
use std::time::Duration;

use axum::http::{Request, StatusCode};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use resource_scheduler_core::asks;
use resource_scheduler_core::state::SampledAt;
use serde_json::Value;

/// 計測を待つ長さ（server の 1 つの問い合わせの長さ 5 秒より短く）。
pub const TIMEOUT: Duration = Duration::from_secs(4);

/// 計測の答えの本文の上限。
const BODY_LIMIT: usize = 1024 * 1024;

/// 聞けなかった訳。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// つなげない。
    Unreachable,
    /// [`TIMEOUT`] の内に答えが揃わない。
    Timeout,
    /// 200 でない答え。
    Returned,
    /// 答えを読めない。
    Unreadable,
}

impl Fail {
    /// 答えに出す訳の鍵。
    pub fn key(self) -> &'static str {
        match self {
            Fail::Unreachable => "unreachable",
            Fail::Timeout => "timeout",
            Fail::Returned => "returned",
            Fail::Unreadable => "unreadable",
        }
    }
}

/// 計測から読んだ今の値。読めなかった値は無い（`None`・空）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub sampled_at: SampledAt,
    pub load1: Option<f64>,
    pub cores: Option<f64>,
    pub used_cores: Option<f64>,
    pub memory_pressure: Option<f64>,
    /// 名と、使っているコアの数（多い順）。
    pub containers: Vec<(String, f64)>,
    pub processes: Vec<(String, f64)>,
    /// 1 つでも聞けなかった問いがあれば、初めの訳。
    pub fail: Option<Fail>,
}

type Sample = (BTreeMap<String, String>, f64);

/// machine-metrics の Prometheus。
#[derive(Clone, Debug)]
pub struct Metrics {
    api: String,
    timeout: Duration,
    client: Client<HttpConnector, Empty<Bytes>>,
}

impl Metrics {
    /// `api` は、聞く先（`http://<host>:<port>`）。
    pub fn new(api: &str) -> Self {
        Self::with_timeout(api, TIMEOUT)
    }

    /// 待つ長さを決めて作る（試験が短くする）。
    pub fn with_timeout(api: &str, timeout: Duration) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(timeout));
        let client = Client::builder(TokioExecutor::new())
            .pool_max_idle_per_host(0)
            .build(connector);
        Self {
            api: api.trim_end_matches('/').to_owned(),
            timeout,
            client,
        }
    }

    /// 表の問いを全て並べて送り、今の値を読む。待つ長さ（既定 [`TIMEOUT`]）を過ぎたら、全てを読めなかったとして返す。
    pub async fn read(&self) -> Reading {
        let all = async {
            tokio::join!(
                self.ask(asks::LOAD1),
                self.ask(asks::HOST_SAMPLED_AT),
                self.ask(asks::CORES),
                self.ask(asks::USED_CORES),
                self.ask(asks::MEMORY_PRESSURE),
                self.ask(asks::PART_SAMPLED_AT),
                self.ask(asks::CONTAINERS),
                self.ask(asks::PROCESSES),
            )
        };
        let Ok((load1, host_at, cores, used, pressure, parts, containers, processes)) =
            tokio::time::timeout(self.timeout, all).await
        else {
            tracing::warn!(api = self.api, "計測が時間の内に答えない");
            return Reading {
                fail: Some(Fail::Timeout),
                ..Reading::default()
            };
        };
        let mut fail = None;
        let mut take = |answer: Result<Vec<Sample>, Fail>| match answer {
            Ok(samples) => samples,
            Err(why) => {
                fail.get_or_insert(why);
                Vec::new()
            }
        };
        let parts = take(parts);
        // 同じ部の系列が 2 つ以上在れば、いちばん古い時刻を取る（古い側に倒す）。
        let part = |name: &str| {
            parts
                .iter()
                .filter(|(labels, _)| labels.get("part").map(String::as_str) == Some(name))
                .map(|(_, at)| *at)
                .reduce(f64::min)
        };
        let sampled_at = SampledAt {
            host: single(&take(host_at)),
            container: part("container"),
            pressure: part("pressure"),
            process: part("process"),
        };
        Reading {
            sampled_at,
            load1: single(&take(load1)),
            cores: single(&take(cores)),
            used_cores: single(&take(used)),
            memory_pressure: single(&take(pressure)),
            containers: named(take(containers), "id"),
            processes: named(take(processes), "name"),
            fail,
        }
    }

    async fn ask(&self, promql: &'static str) -> Result<Vec<Sample>, Fail> {
        let uri = format!("{}/api/v1/query?query={}", self.api, asks::encode(promql));
        let request = Request::get(uri)
            .body(Empty::new())
            .map_err(|e| self.fail(&e, Fail::Unreadable))?;
        let response = self.client.request(request).await.map_err(|e| {
            let why = if e.is_connect() {
                Fail::Unreachable
            } else {
                Fail::Unreadable
            };
            self.fail(&e, why)
        })?;
        let status = response.status();
        let body = Limited::new(response.into_body(), BODY_LIMIT)
            .collect()
            .await
            .map_err(|e| self.fail(&e, Fail::Unreadable))?
            .to_bytes();
        if status != StatusCode::OK {
            return Err(self.fail(&status.as_u16(), Fail::Returned));
        }
        parse_vector(&body).ok_or_else(|| self.fail(&"200 unreadable answer", Fail::Unreadable))
    }

    fn fail(&self, error: &dyn std::fmt::Display, why: Fail) -> Fail {
        tracing::warn!(api = self.api, %error, why = why.key(), "計測に聞けない");
        why
    }
}

/// 系列が 1 つだけの答えの値。系列が無い・2 つ以上なら無い。
fn single(samples: &[Sample]) -> Option<f64> {
    match samples {
        [(_, value)] => Some(*value),
        _ => None,
    }
}

/// label `label` の名と値の並び（値の大きい順）。label の無い系列は捨てる。
fn named(samples: Vec<Sample>, label: &str) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = samples
        .into_iter()
        .filter_map(|(mut labels, value)| Some((labels.remove(label)?, value)))
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// `query` の答え（`resultType` が `vector`）を読む。有限でない値（`NaN`・`+Inf`）の系列は捨てる。形が違えば `None`。
fn parse_vector(body: &[u8]) -> Option<Vec<Sample>> {
    let answer: Value = serde_json::from_slice(body).ok()?;
    if answer["status"] != "success" || answer["data"]["resultType"] != "vector" {
        return None;
    }
    let mut out = Vec::new();
    for series in answer["data"]["result"].as_array()? {
        let labels = series["metric"]
            .as_object()?
            .iter()
            .filter(|(name, _)| name.as_str() != "__name__")
            .map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
            .collect::<Option<BTreeMap<_, _>>>()?;
        let value: f64 = series["value"].as_array()?.get(1)?.as_str()?.parse().ok()?;
        if value.is_finite() {
            out.push((labels, value));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_の答えを読む() {
        let body = br#"{"status":"success","data":{"resultType":"vector","result":[
            {"metric":{"__name__":"x","part":"pressure"},"value":[100.5,"99.25"]}]}}"#;
        let got = parse_vector(body).expect("読める");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0.get("part").map(String::as_str), Some("pressure"));
        assert!(!got[0].0.contains_key("__name__"));
        assert!((got[0].1 - 99.25).abs() < f64::EPSILON);
    }

    #[test]
    fn 空の系列は空の並び() {
        let body = br#"{"status":"success","data":{"resultType":"vector","result":[]}}"#;
        assert_eq!(parse_vector(body), Some(Vec::new()));
    }

    #[test]
    fn 有限でない値の系列は捨てる() {
        let body = br#"{"status":"success","data":{"resultType":"vector","result":[
            {"metric":{},"value":[1,"NaN"]},{"metric":{},"value":[1,"+Inf"]},{"metric":{},"value":[1,"2"]}]}}"#;
        assert_eq!(parse_vector(body).map(|v| v.len()), Some(1));
    }

    #[test]
    fn 形の違う答えは読めない() {
        assert_eq!(parse_vector(b"not json"), None);
        assert_eq!(parse_vector(br#"{"status":"error"}"#), None);
        assert_eq!(
            parse_vector(br#"{"status":"success","data":{"resultType":"matrix","result":[]}}"#),
            None
        );
    }

    #[test]
    fn 系列が二つ以上なら_一つの値としては読まない() {
        let two = vec![(BTreeMap::new(), 1.0), (BTreeMap::new(), 2.0)];
        assert_eq!(single(&two), None);
        assert_eq!(single(&[]), None);
    }

    #[test]
    fn 名ごとの値は大きい順で_label_の無い系列は捨てる() {
        let with =
            |name: &str, value: f64| (BTreeMap::from([("id".to_owned(), name.to_owned())]), value);
        let got = named(
            vec![with("a", 0.1), (BTreeMap::new(), 9.0), with("b", 0.5)],
            "id",
        );
        assert_eq!(got, vec![("b".to_owned(), 0.5), ("a".to_owned(), 0.1)]);
    }
}
