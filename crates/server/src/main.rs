//! resource-scheduler の server を起こす binary（image の中の /resource-scheduler-server）。
//! - DB の path は `RESOURCE_SCHEDULER_DB`（既定 `/data/resource-scheduler.db`）、待ち受ける所は `RESOURCE_SCHEDULER_LISTEN`（既定 `0.0.0.0:8080`）。
//! - 計測（machine-metrics の Prometheus）の聞く先は `RESOURCE_SCHEDULER_METRICS`（既定 `http://machine-metrics.box:9090`）。読むだけ。
//! - 止める合図（SIGTERM・SIGINT）で新しい問い合わせを断り、走っている物を終えてから閉じる。
//! - 副命令 `manual on|off|show --by <名>`・`export`・`import <file>` は、server を起こさずに、DB の「手の道の間」を
//!   替える・読む、記録をまとめて出す・判じないで入れる
//!   （止めた container の volume の DB に打つ。同じ DB を開いた server が動いている間は打たない。DB の file が
//!   無ければ、作らずに 1 で終わる）。
//! - 外から届かないのは、container の口を host の 127.0.0.1 にだけ出すから（`-p 127.0.0.1:8812:8080`）。守りの層の `Host` の照らしは、
//!   browser の中のページからの要求を断るための物で、網の上の相手は止めない。container の外で起こす時は
//!   `RESOURCE_SCHEDULER_LISTEN=127.0.0.1:8812` と書く。
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use axum::http::Method;
use resource_scheduler::db::Db;
use resource_scheduler::metrics::Metrics;
use resource_scheduler::patrol::{self, Patrol};
use resource_scheduler::{app, offline};
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        let words: Vec<&str> = args.iter().map(String::as_str).collect();
        // 入れる記録は、file から読む（中身は ImportRecords の入力の JSON）。
        let call = match words.as_slice() {
            ["import", file] => match tokio::fs::read_to_string(file).await {
                Ok(text) => Some((Method::POST, "/records", Some(text))),
                Err(e) => {
                    eprintln!("resource-scheduler: {file} を読めない: {e}");
                    return ExitCode::FAILURE;
                }
            },
            other => offline_call(other),
        };
        return match call {
            Some((method, path, body)) => run_offline(method, path, body).await,
            None => {
                eprintln!(
                    "使い方: resource-scheduler-server（引数無しで server を起こす。RESOURCE_SCHEDULER_DB・RESOURCE_SCHEDULER_LISTEN・RESOURCE_SCHEDULER_METRICS で決める）\n        resource-scheduler-server manual on|off --by <名>（server を起こさずに、DB の「手の道の間」を替える）\n        resource-scheduler-server manual show\n        resource-scheduler-server export（今効いている割り当てと流れている回を、JSON で出す）\n        resource-scheduler-server import <file>（file の JSON の記録を、判じないで入れる）"
                );
                ExitCode::from(2)
            }
        };
    }
    // 色の制御字は付けない（container の log を grep で読むため。端末に出すことは無い）。
    tracing_subscriber::fmt()
        .with_target(false)
        .with_ansi(false)
        .init();
    match serve().await {
        Ok(()) => {
            tracing::info!("resource-scheduler stopped");
            ExitCode::SUCCESS
        }
        Err(e) => {
            tracing::error!("resource-scheduler: {e}");
            ExitCode::FAILURE
        }
    }
}

/// 副命令の引数を、打つ操作（method・path・本文）にする。読めなければ `None`。
fn offline_call(words: &[&str]) -> Option<(Method, &'static str, Option<String>)> {
    match words {
        ["manual", "show"] => Some((Method::GET, "/manual", None)),
        ["export"] => Some((Method::GET, "/records", None)),
        ["manual", turn @ ("on" | "off"), "--by", by] => Some((
            Method::PUT,
            "/manual",
            Some(serde_json::json!({ "on": *turn == "on", "by": by }).to_string()),
        )),
        _ => None,
    }
}

/// server を起こさずに、DB へ操作を 1 つ打つ。答えの本文を標準出力に出し、200 のほかは 1 で終わる。
async fn run_offline(method: Method, path: &str, body: Option<String>) -> ExitCode {
    let db_path = std::env::var("RESOURCE_SCHEDULER_DB")
        .unwrap_or_else(|_| "/data/resource-scheduler.db".to_owned());
    let answer = async {
        // 無い DB は作らない（空の DB を「手の道の間」にして、済んだと答えないため）。
        let db = Arc::new(Db::open_existing(Path::new(&db_path)).await?);
        let answer = offline::call(db.clone(), method, path, body).await;
        db.close().await;
        answer
    };
    match answer.await {
        Ok((status, text)) => {
            println!("{text}");
            if status.is_success() {
                ExitCode::SUCCESS
            } else {
                eprintln!("resource-scheduler: {status}");
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("resource-scheduler: {e}");
            ExitCode::FAILURE
        }
    }
}

/// 起きて、止める合図まで受け続ける。
async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::var("RESOURCE_SCHEDULER_DB")
        .unwrap_or_else(|_| "/data/resource-scheduler.db".to_owned());
    let listen =
        std::env::var("RESOURCE_SCHEDULER_LISTEN").unwrap_or_else(|_| "0.0.0.0:8080".to_owned());
    let metrics_api = std::env::var("RESOURCE_SCHEDULER_METRICS")
        .unwrap_or_else(|_| "http://machine-metrics.box:9090".to_owned());
    // container の中では PID 1 になる。PID 1 は、受け口を作らないと止める合図を無視するので、DB を開く前に作る。
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let db = Arc::new(Db::open(Path::new(&path)).await?);
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    // 待ち受けた所を出す（port を 0 にして空いた port を取らせた時も、取れた port が読める）。
    tracing::info!(
        "resource-scheduler {} listen={} db={} metrics={}",
        env!("CARGO_PKG_VERSION"),
        listener.local_addr()?,
        path,
        metrics_api
    );
    let metrics = Arc::new(Metrics::new(&metrics_api));
    // 見回りは、server と同じ process の中で回す。
    let patrol = Arc::new(Patrol::starting());
    let patrolling = tokio::spawn(patrol::run(db.clone(), patrol.clone()));
    axum::serve(listener, app(db.clone(), metrics, patrol))
        .with_graceful_shutdown(async move {
            let name = tokio::select! {
                _ = term.recv() => "SIGTERM",
                _ = int.recv() => "SIGINT",
            };
            tracing::info!("signal {name}");
        })
        .await?;
    // 見回りを止めてから DB を閉じる（途中の見回りは、書かずに終わる）。
    patrolling.abort();
    let _ = patrolling.await;
    db.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 副命令の引数を操作にする() {
        assert_eq!(
            offline_call(&["manual", "show"]),
            Some((Method::GET, "/manual", None))
        );
        assert_eq!(
            offline_call(&["export"]),
            Some((Method::GET, "/records", None))
        );
        let (method, path, body) =
            offline_call(&["manual", "on", "--by", "devops-a"]).expect("読める");
        assert_eq!((method, path), (Method::PUT, "/manual"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body.expect("本文")).expect("JSON"),
            serde_json::json!({ "on": true, "by": "devops-a" })
        );
        let (_, _, body) = offline_call(&["manual", "off", "--by", "devops-a"]).expect("読める");
        assert!(body.expect("本文").contains("\"on\":false"));
        // 読めない形は、server を起こさずに使い方を出す。
        for words in [
            &["manual"][..],
            &["manual", "on"],
            &["manual", "on", "--by"],
            &["manual", "maybe", "--by", "devops-a"],
            &["serve"],
        ] {
            assert_eq!(offline_call(words), None, "{words:?}");
        }
    }
}
