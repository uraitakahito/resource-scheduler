//! resource-scheduler の server を起こす binary（image の中の /resource-scheduler-server）。
//! - DB の path は `RESOURCE_SCHEDULER_DB`（既定 `/data/resource-scheduler.db`）、待ち受ける所は `RESOURCE_SCHEDULER_LISTEN`（既定 `0.0.0.0:8080`）。
//! - 計測（machine-metrics の Prometheus）の聞く先は `RESOURCE_SCHEDULER_METRICS`（既定 `http://machine-metrics.box:9090`）。読むだけ。
//! - 止める合図（SIGTERM・SIGINT）で新しい問い合わせを断り、走っている物を終えてから閉じる。
//! - 外から届かないのは、container の口を host の 127.0.0.1 にだけ出すから（`-p 127.0.0.1:8812:8080`）。守りの層の `Host` の照らしは、
//!   browser の中のページからの要求を断るための物で、網の上の相手は止めない。container の外で起こす時は
//!   `RESOURCE_SCHEDULER_LISTEN=127.0.0.1:8812` と書く。
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use resource_scheduler::app;
use resource_scheduler::db::Db;
use resource_scheduler::metrics::Metrics;
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().len() > 1 {
        eprintln!(
            "使い方: resource-scheduler-server（引数は取らない。RESOURCE_SCHEDULER_DB・RESOURCE_SCHEDULER_LISTEN・RESOURCE_SCHEDULER_METRICS で決める）"
        );
        return ExitCode::from(2);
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
    axum::serve(listener, app(db.clone(), metrics))
        .with_graceful_shutdown(async move {
            let name = tokio::select! {
                _ = term.recv() => "SIGTERM",
                _ = int.recv() => "SIGINT",
            };
            tracing::info!("signal {name}");
        })
        .await?;
    db.close().await;
    Ok(())
}
