use axum::Json;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use hangar_types::api::Failure;

pub type Result<T> = std::result::Result<T, Error>;

pub enum Error {
    /// The person can do something about it, or has to know.
    Refused(StatusCode, String),
    /// Too much was tried. Again after this many seconds.
    TooMany(u64),
    /// Only for the log.
    Internal(anyhow::Error),
}

impl Error {
    pub fn new(status: StatusCode, text: impl Into<String>) -> Self {
        Self::Refused(status, text.into())
    }

    /// For the person to read.
    pub fn text(&self) -> String {
        match self {
            Self::Refused(_, text) => text.clone(),
            Self::TooMany(seconds) => format!("There were too many attempts. Try again in {seconds} seconds"),
            Self::Internal(error) => {
                log::error!("{error:#}");
                "Something went wrong in the server. Its log says what".to_owned()
            }
        }
    }
}

impl<E: Into<anyhow::Error>> From<E> for Error {
    fn from(error: E) -> Self {
        Self::Internal(error.into())
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let error = self.text();
        match self {
            Self::Refused(status, _) => (status, Json(Failure { error })).into_response(),
            Self::TooMany(seconds) => {
                (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, seconds.to_string())], Json(Failure { error })).into_response()
            }
            Self::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(Failure { error })).into_response(),
        }
    }
}

/// Ends the function with a refusal, as `bail!` does.
macro_rules! refuse {
    ($status:ident, $($text:tt)*) => {
        return Err($crate::error::Error::new(axum::http::StatusCode::$status, format!($($text)*)))
    };
}
pub(crate) use refuse;
