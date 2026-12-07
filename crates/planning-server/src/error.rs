//! Machine-readable API errors.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use planning_core::server_protocol::ErrorResponse;

#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub error: String,
    pub code: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            status,
            error: error.into(),
            code: code.into(),
        }
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", message)
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
            message,
        )
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message)
    }

    pub fn response(&self) -> ErrorResponse {
        ErrorResponse {
            error: self.error.clone(),
            code: self.code.clone(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.response())).into_response()
    }
}

/// Convert a domain error string into a guard failure. Domain validation
/// failures are `422`; explicit state conflicts use [`ApiError::conflict`].
pub fn invalid_domain(error: impl Into<String>) -> ApiError {
    ApiError::invalid(error)
}
