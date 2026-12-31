//! 計測（machine-metrics の Prometheus）に送る問いの表。
//!
//! 送る問いの字（PromQL）は、ここの定数だけ。呼びの引数から組まない。

/// 1 分の load average。
pub const LOAD1: &str = "node_load1";

/// host の値の標本が取れた時刻（Unix の秒）。
pub const HOST_SAMPLED_AT: &str = "timestamp(node_load1)";

/// コアの数。
pub const CORES: &str = "count(count by (cpu) (node_cpu_seconds_total))";

/// 使っているコアの数（1 分の平均）。
pub const USED_CORES: &str = r#"sum(rate(node_cpu_seconds_total{mode!="idle"}[1m]))"#;

/// memory pressure の段（1 分の内の最大）。
pub const MEMORY_PRESSURE: &str = "max_over_time(machine_metrics_memory_pressure_level[1m])";

/// 値を取る部（label `part`）ごとの、最後に取れた時刻（Unix の秒）。
pub const PART_SAMPLED_AT: &str = "machine_metrics_job_last_success_timestamp_seconds";

/// container の名（label `id`）ごとの、使っているコアの数（多い順に 10）。
pub const CONTAINERS: &str =
    "topk(10, sum by (id) (rate(machine_metrics_container_cpu_seconds_total[1m])))";

/// process の名（label `name`）ごとの、使っているコアの数（多い順に 10）。
pub const PROCESSES: &str =
    "topk(10, sum by (name) (rate(machine_metrics_process_cpu_seconds_total[5m])))";

/// 送ってよい問いの全て。
pub const ALL: &[&str] = &[
    LOAD1,
    HOST_SAMPLED_AT,
    CORES,
    USED_CORES,
    MEMORY_PRESSURE,
    PART_SAMPLED_AT,
    CONTAINERS,
    PROCESSES,
];

/// 問いの字を、URL の query の値に書ける形にする（英数字と `-._~` のほかは `%XX`）。
pub fn encode(promql: &str) -> String {
    let mut out = String::with_capacity(promql.len() * 3);
    for byte in promql.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 記号と空白は百分率の形になる() {
        assert_eq!(encode("a b"), "a%20b");
        assert_eq!(
            encode(r#"x{mode!="idle"}[1m]"#),
            "x%7Bmode%21%3D%22idle%22%7D%5B1m%5D"
        );
    }

    #[test]
    fn 英数字と四つの記号はそのまま() {
        assert_eq!(encode("node_load1-._~"), "node_load1-._~");
    }

    #[test]
    fn 表の問いは重ならない() {
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
