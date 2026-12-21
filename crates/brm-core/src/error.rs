use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCode {
    Unavailable,
    AuthRequired,
    RateLimited,
    Forbidden,
    Unsupported,
    TooLarge,
    ConversionFailed,
    Network,
    DownloadFailed,
    Cancelled,
    Timeout,
    Interrupted,
    CollisionExpired,
    DeviceExpired,
}

impl FailureCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::AuthRequired => "auth_required",
            Self::RateLimited => "rate_limited",
            Self::Forbidden => "forbidden",
            Self::Unsupported => "unsupported",
            Self::TooLarge => "too_large",
            Self::ConversionFailed => "conversion_failed",
            Self::Network => "network",
            Self::DownloadFailed => "download_failed",
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
            Self::Interrupted => "interrupted",
            Self::CollisionExpired => "collision_expired",
            Self::DeviceExpired => "device_expired",
        }
    }
}

#[derive(Debug, Error)]
pub enum AppError {
    #[error("{message}")]
    Http {
        status: u16,
        code: String,
        message: String,
    },
    #[error("{0}")]
    Internal(String),
}

impl AppError {
    pub fn http(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Http {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn bad_request(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::http(400, code, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::http(401, "unauthorized", message)
    }

    pub fn forbidden(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::http(403, code, message)
    }

    pub fn not_found(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::http(404, code, message)
    }

    pub fn conflict(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::http(409, code, message)
    }

    pub fn gone(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::http(410, code, message)
    }

    pub fn unprocessable(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::http(422, code, message)
    }

    pub fn too_many_requests(message: impl Into<String>) -> Self {
        Self::http(429, "rate_limited", message)
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::Http { status, .. } => *status,
            Self::Internal(_) => 500,
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Self::Http { code, .. } => code.as_str(),
            Self::Internal(_) => "internal_error",
        }
    }

    pub fn public_message(&self) -> &str {
        match self {
            Self::Http { message, .. } => message.as_str(),
            Self::Internal(_) => "Error interno del servidor.",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub error: ApiErrorDetail,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiErrorDetail {
    pub code: String,
    pub message: String,
}

impl From<&AppError> for ApiErrorBody {
    fn from(err: &AppError) -> Self {
        Self {
            error: ApiErrorDetail {
                code: err.code().to_string(),
                message: err.public_message().to_string(),
            },
        }
    }
}
