//! 操作に共通の誤りの作り方。
use axum::http::{HeaderName, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// 生成した層の外（守りの層）で返す誤りの答え。生成した層の誤りと同じ restJson1 の形にする:
/// header `X-Amzn-Errortype` に定義の型の名（`kind`）、本文は JSON の `{"message":…}`。
pub fn reply(status: StatusCode, kind: &'static str, message: &str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (HeaderName::from_static("x-amzn-errortype"), kind),
        ],
        serde_json::json!({ "message": message }).to_string(),
    )
        .into_response()
}

use resource_scheduler_sdk::error::{
    AskPermitError, BeatRunError, BeginRunError, BeginShotError, EndRunError, ExportRecordsError,
    GetLinesError, GetManualError, GetScopeError, ImportHandAsksError, ImportRecordsError,
    InternalError, LinesMismatch, ListAsksError, ListHistoryError, ListNoticesError,
    ListPermitsError, ListRunsError, ManualMode, NotManualMode, PlacePermitError, PutLinesError,
    PutScopeError, RemovePermitError, ReplayHandAsksError, ReportGoneError, SetAutoError,
    SetManualError, TakeNoticeError, Unavailable, ValidationException, WithdrawAskError,
};

/// 「手の道の間」の字。
const MANUAL: &str =
    "手の道の間です。resource-scheduler は書きません（判じは、host の file の仕組みでします）";
/// 「手の道の間」でない時に、判じないで入れる記録を断る字。
const NOT_MANUAL: &str = "手の道の間ではありません。判じないで入れる記録は受けません（受けるのは、push の確かめの回だけ）";
/// 混んでいる時の字。
const BUSY: &str = "混んでいます。少し待って送り直してください";
/// server の中の失敗の字（訳は記録にだけ書く）。
const INTERNAL: &str = "server の中で失敗しました";

/// 操作の失敗。
#[derive(Debug)]
pub enum Failure {
    /// 混んでいる（503。送り直せば通る見込み）。
    Busy,
    /// server の中の失敗（500）。訳は作った時に記録に書いてある。
    Internal,
    /// 引数の誤り（400）。
    Invalid(String),
    /// 線の値の組が、覚えた組と違う（409）。
    Lines(String),
    /// 「手の道の間」なので、書かない（409）。
    Manual,
    /// 「手の道の間」でないので、判じないで入れる記録は受けない（409）。
    NotManual,
}

impl Failure {
    /// DB の誤り。接続を待ちきれなければ混んでいる、ほかは中の失敗。
    pub fn db(operation: &str, error: sqlx::Error) -> Self {
        match error {
            sqlx::Error::PoolTimedOut => Failure::Busy,
            error => Failure::internal(operation, &error),
        }
    }

    /// 中の失敗。訳を記録に書く（字は答えに出さない）。
    pub fn internal(operation: &str, error: &dyn std::fmt::Display) -> Self {
        tracing::error!(operation, %error, "internal failure");
        Failure::Internal
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Failure::Invalid(message.into())
    }

    fn busy() -> Unavailable {
        Unavailable {
            message: BUSY.to_owned(),
        }
    }

    fn manual() -> ManualMode {
        ManualMode {
            message: MANUAL.to_owned(),
        }
    }

    fn internal_error() -> InternalError {
        InternalError {
            message: INTERNAL.to_owned(),
        }
    }

    fn validation(message: String) -> ValidationException {
        ValidationException {
            message,
            field_list: None,
        }
    }

    /// 返す形を持たない操作で起きた誤り（作りの誤り）。記録に書き、中の失敗で返す。
    fn unexpected(self) -> InternalError {
        tracing::error!(failure = ?self, "failure the operation cannot answer with");
        Failure::internal_error()
    }
}

/// 引数の誤りも、線の値の違いも返さない操作（読むだけ）。
macro_rules! from_failure_plain {
    ($($error:ident),*) => {$(
        impl From<Failure> for $error {
            fn from(failure: Failure) -> Self {
                match failure {
                    Failure::Busy => $error::Unavailable(Failure::busy()),
                    Failure::Internal => $error::InternalError(Failure::internal_error()),
                    other @ (Failure::Invalid(_)
                    | Failure::Lines(_)
                    | Failure::Manual
                    | Failure::NotManual) => $error::InternalError(other.unexpected()),
                }
            }
        }
    )*};
}

/// 引数の誤りだけを返す操作（「手の道の間」も書く操作）。
macro_rules! from_failure_always {
    ($($error:ident),*) => {$(
        impl From<Failure> for $error {
            fn from(failure: Failure) -> Self {
                match failure {
                    Failure::Busy => $error::Unavailable(Failure::busy()),
                    Failure::Internal => $error::InternalError(Failure::internal_error()),
                    Failure::Invalid(m) => $error::ValidationException(Failure::validation(m)),
                    other @ (Failure::Lines(_) | Failure::Manual | Failure::NotManual) => {
                        $error::InternalError(other.unexpected())
                    }
                }
            }
        }
    )*};
}

/// 引数の誤りを返す、書く操作（「手の道の間」は断る）。
macro_rules! from_failure_invalid {
    ($($error:ident),*) => {$(
        impl From<Failure> for $error {
            fn from(failure: Failure) -> Self {
                match failure {
                    Failure::Busy => $error::Unavailable(Failure::busy()),
                    Failure::Internal => $error::InternalError(Failure::internal_error()),
                    Failure::Invalid(m) => $error::ValidationException(Failure::validation(m)),
                    Failure::Manual => $error::ManualMode(Failure::manual()),
                    other @ (Failure::Lines(_) | Failure::NotManual) => {
                        $error::InternalError(other.unexpected())
                    }
                }
            }
        }
    )*};
}

/// 引数の誤りと、線の値の違いを返す操作（判じる操作）。
macro_rules! from_failure_judged {
    ($($error:ident),*) => {$(
        impl From<Failure> for $error {
            fn from(failure: Failure) -> Self {
                match failure {
                    Failure::Busy => $error::Unavailable(Failure::busy()),
                    Failure::Internal => $error::InternalError(Failure::internal_error()),
                    Failure::Invalid(m) => $error::ValidationException(Failure::validation(m)),
                    Failure::Lines(message) => $error::LinesMismatch(LinesMismatch { message }),
                    Failure::Manual => $error::ManualMode(Failure::manual()),
                    other @ Failure::NotManual => $error::InternalError(other.unexpected()),
                }
            }
        }
    )*};
}

from_failure_plain!(
    GetLinesError,
    ListPermitsError,
    ListRunsError,
    ListNoticesError,
    ListAsksError,
    GetScopeError,
    GetManualError,
    ExportRecordsError
);
from_failure_invalid!(
    PutLinesError,
    RemovePermitError,
    BeatRunError,
    EndRunError,
    ReportGoneError,
    TakeNoticeError,
    WithdrawAskError,
    PutScopeError,
    SetAutoError
);
from_failure_judged!(
    PlacePermitError,
    BeginRunError,
    BeginShotError,
    AskPermitError
);
from_failure_always!(
    SetManualError,
    ImportHandAsksError,
    ListHistoryError,
    ReplayHandAsksError
);

/// 判じないで入れる操作（「手の道の間」でなければ断る）。
impl From<Failure> for ImportRecordsError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Busy => ImportRecordsError::Unavailable(Failure::busy()),
            Failure::Internal => ImportRecordsError::InternalError(Failure::internal_error()),
            Failure::Invalid(m) => ImportRecordsError::ValidationException(Failure::validation(m)),
            Failure::NotManual => ImportRecordsError::NotManualMode(NotManualMode {
                message: NOT_MANUAL.to_owned(),
            }),
            other @ (Failure::Lines(_) | Failure::Manual) => {
                ImportRecordsError::InternalError(other.unexpected())
            }
        }
    }
}
