use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use kbots_core::CoreError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ErrorBody {
    pub error: String,
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, msg)
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, msg)
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, msg)
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, msg)
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, msg)
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, msg)
    }
}

impl From<CoreError> for ApiError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::NotFound(m) => Self::not_found(m),
            CoreError::Conflict(m) => Self::conflict(m),
            CoreError::InvalidInput(m) => Self::bad_request(m),
            CoreError::Unauthorized(m) => Self::unauthorized(m),
            CoreError::Forbidden(m) => Self::forbidden(m),
            CoreError::Timeout(m) => Self::new(StatusCode::GATEWAY_TIMEOUT, m),
            CoreError::Cancelled(m) => Self::new(StatusCode::CONFLICT, m),
            CoreError::Sandbox(m)
            | CoreError::Harness(m)
            | CoreError::Integration(m)
            | CoreError::Crypto(m)
            | CoreError::Internal(m) => Self::internal(m),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if self.status.is_server_error() {
            tracing::error!(
                target: "kbots_server::error",
                status = self.status.as_u16(),
                error = %self.message,
                "internal API error response"
            );
        } else if self.status.is_client_error() {
            tracing::debug!(
                target: "kbots_server::error",
                status = self.status.as_u16(),
                error = %self.message,
                "client API error response"
            );
        }
        (
            self.status,
            Json(ErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

pub type ApiResult<T> = std::result::Result<T, ApiError>;
