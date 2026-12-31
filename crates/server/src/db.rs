//! SQLite の DB（migrations/）。書く接続は 1 本、読む接続は [`READS`] 本。
//!
//! - DB の file は持ち主だけが読み書きできる形（600）で作り、開くたびに 600 に直す。SQLite は WAL と共有の記憶の
//!   file（`-wal`・`-shm`）を DB の file と同じ形で作るので、それらも 600 になる。
//! - 時刻は resource-scheduler の字（UTC・ミリ秒まで・24 字）で残し、字の順で比べる（[`stamp`]）。
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

/// 書く接続を待つ長さ。過ぎれば混んでいる（503）。
pub const WRITE_WAIT: Duration = Duration::from_secs(2);
/// 読む接続を待つ長さ。
pub const READ_WAIT: Duration = Duration::from_secs(3);
/// 開く時に、初めの接続を待つ長さ（合わせて）。
pub const OPEN_WAIT: Duration = Duration::from_secs(30);
/// 読む接続の数。
pub const READS: u32 = 4;
/// DB の file の形（持ち主だけが読み書きできる）。
pub const FILE_MODE: u32 = 0o600;

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// 開いた DB。
pub struct Db {
    read: SqlitePool,
    write: SqlitePool,
}

/// 開けない訳。
#[derive(Debug)]
pub enum OpenError {
    /// DB の file が無い（[`Db::open_existing`]）。
    Missing(std::path::PathBuf),
    File(std::io::Error),
    Db(sqlx::Error),
    Migrate(sqlx::migrate::MigrateError),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Missing(path) => write!(
                f,
                "DB の file が無い: {}（server と同じ volume を付けたか・RESOURCE_SCHEDULER_DB が合っているかを確かめる）",
                path.display()
            ),
            OpenError::File(e) => write!(f, "DB の file を 600 で作れない: {e}"),
            OpenError::Db(e) => write!(f, "DB を開けない: {e}"),
            OpenError::Migrate(e) => write!(f, "DB の移行に落ちた: {e}"),
        }
    }
}

impl std::error::Error for OpenError {}

/// 時刻（1970 年からのミリ秒）を DB の字にする（UTC・ミリ秒まで・24 字）。
pub fn stamp(millis: u64) -> String {
    let secs = millis / 1000;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        millis % 1000
    )
}

/// 今の時刻（Unix の秒）。
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// 今の時刻（Unix のミリ秒）。
pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// 今の時刻の字。
pub fn now() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    stamp(millis)
}

/// 1970-01-01 からの日の数を、年・月・日にする（グレゴリオ暦。Howard Hinnant の days_from_civil の逆）。
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

impl Db {
    /// DB を開き、移行を流す。file が無ければ 600 で作り、在れば 600 に直す。
    pub async fn open(path: &Path) -> Result<Self, OpenError> {
        protect(path).await.map_err(OpenError::File)?;
        // 一時の物は memory に置く（動かす image には /tmp が無い）。
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5))
            .pragma("temp_store", "MEMORY")
            .foreign_keys(true);
        let write = connect(
            SqlitePoolOptions::new()
                .max_connections(1)
                .acquire_timeout(WRITE_WAIT),
            options.clone(),
        )
        .await
        .map_err(OpenError::Db)?;
        MIGRATOR.run(&write).await.map_err(OpenError::Migrate)?;
        let read = connect(
            SqlitePoolOptions::new()
                .max_connections(READS)
                .acquire_timeout(READ_WAIT),
            options.read_only(true),
        )
        .await
        .map_err(OpenError::Db)?;
        Ok(Self { read, write })
    }

    /// 在る DB だけを開く。file が無ければ、作らずに断る（server を起こさずに打つ副命令の口。volume の付け忘れや
    /// path の打ち間違いで、空の DB を作ってそこに書いてしまわないため）。
    pub async fn open_existing(path: &Path) -> Result<Self, OpenError> {
        let found = tokio::fs::metadata(path)
            .await
            .is_ok_and(|meta| meta.is_file());
        if !found {
            return Err(OpenError::Missing(path.to_owned()));
        }
        Self::open(path).await
    }

    /// 読む接続の pool。
    pub fn read(&self) -> &SqlitePool {
        &self.read
    }

    /// 書く接続の pool（1 本。書く transaction は 1 つずつ進む）。
    pub fn write(&self) -> &SqlitePool {
        &self.write
    }

    pub async fn close(&self) {
        self.read.close().await;
        self.write.close().await;
    }
}

/// pool を作り、初めの接続を張る。初めの接続が pool の待ちの長さ（[`WRITE_WAIT`]・[`READ_WAIT`]）で時間切れに
/// なったら、[`OPEN_WAIT`] まで張り直す。pool の待ちの長さは、応える時に混んでいるかを見る物で、開く時の disk や
/// CPU の遅さをそれで切ると、起きられない（混んだ環境で、初めの接続が待ちの長さを越えて、開けなかった事がある）。
/// 時間切れのほかの誤り（file を開けない・DB でない file など）は、すぐ返す。
async fn connect(
    pool: SqlitePoolOptions,
    options: SqliteConnectOptions,
) -> Result<SqlitePool, sqlx::Error> {
    let began = Instant::now();
    loop {
        match pool.clone().connect_with(options.clone()).await {
            Err(sqlx::Error::PoolTimedOut) if began.elapsed() < OPEN_WAIT => {}
            other => return other,
        }
    }
}

/// DB の file と、在れば `-wal`・`-shm` を 600 にする。DB の file が無ければ、空の file を 600 で作る
/// （SQLite に作らせると、umask の形（多くは 644）になるため）。
async fn protect(path: &Path) -> std::io::Result<()> {
    tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(FILE_MODE)
        .open(path)
        .await?;
    for suffix in ["", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match tokio::fs::set_permissions(&name, std::fs::Permissions::from_mode(FILE_MODE)).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !suffix.is_empty() => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_is_utc_with_millis() {
        assert_eq!(stamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(stamp(1_798_243_200_123), "2026-12-26T00:00:00.123Z");
        assert_eq!(stamp(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }
}
