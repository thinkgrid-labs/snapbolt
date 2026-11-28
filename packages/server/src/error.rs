//! Request errors and their HTTP mapping.
//!
//! Client-facing messages are fixed strings: upstream addresses, resolver output
//! and decoder internals are logged, never echoed.

use crate::net::PolicyError;
use axum::{
    body::Body,
    http::{header, HeaderValue, Response, StatusCode},
};
use snapbolt_core::OptimizerError;

#[derive(Debug, Clone)]
pub enum AppError {
    BadRequest(String),
    Policy(PolicyError),
    SourceTooLarge,
    UpstreamStatus(u16),
    UpstreamTimeout,
    UpstreamRedirect,
    UpstreamUnreachable,
    Busy,
    /// The job's estimated memory exceeds the whole `MEMORY_BUDGET_BYTES`.
    OverMemoryBudget,
    Optimize(String, StatusCode),
    Internal,
}

impl From<OptimizerError> for AppError {
    fn from(e: OptimizerError) -> Self {
        let status = match &e {
            OptimizerError::UnsupportedInput(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            OptimizerError::DecodeError(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            OptimizerError::ImageTooLarge { .. } | OptimizerError::AvifTooLarge { .. } => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            OptimizerError::InvalidDimensions(_) | OptimizerError::InvalidQuality(_) => {
                StatusCode::BAD_REQUEST
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let message = match &e {
            OptimizerError::DecodeError(_) => {
                "source is not a decodable JPEG, PNG or WebP image".into()
            }
            OptimizerError::UnsupportedInput(_) => "source image format is not supported".into(),
            OptimizerError::ImageTooLarge { width, height } => {
                format!("source image is too large ({width}x{height})")
            }
            OptimizerError::AvifTooLarge {
                width,
                height,
                max_pixels,
            } => format!(
                "AVIF output of {width}x{height} exceeds MAX_AVIF_OUTPUT_PIXELS ({max_pixels}); \
                 request a smaller size or another format"
            ),
            OptimizerError::InvalidDimensions(m) | OptimizerError::InvalidQuality(m) => m.clone(),
            _ => "image could not be encoded".into(),
        };
        AppError::Optimize(message, status)
    }
}

impl AppError {
    pub fn status_and_message(&self) -> (StatusCode, String) {
        match self {
            AppError::BadRequest(m) => (StatusCode::BAD_REQUEST, m.clone()),
            AppError::Policy(PolicyError::Invalid(why)) => {
                (StatusCode::BAD_REQUEST, format!("invalid url: {why}"))
            }
            AppError::Policy(PolicyError::DomainNotAllowed) => (
                StatusCode::FORBIDDEN,
                "Domain not in ALLOWED_DOMAINS".into(),
            ),
            AppError::Policy(PolicyError::ForbiddenAddress) => (
                StatusCode::FORBIDDEN,
                "destination address is not allowed".into(),
            ),
            AppError::SourceTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "source image exceeds MAX_SOURCE_BYTES".into(),
            ),
            AppError::UpstreamStatus(code) => (
                StatusCode::BAD_GATEWAY,
                format!("upstream responded with HTTP {code}"),
            ),
            AppError::UpstreamTimeout => (StatusCode::GATEWAY_TIMEOUT, "upstream timed out".into()),
            AppError::UpstreamRedirect => (
                StatusCode::BAD_GATEWAY,
                "too many upstream redirects".into(),
            ),
            AppError::UpstreamUnreachable => (
                StatusCode::BAD_GATEWAY,
                "upstream could not be reached".into(),
            ),
            AppError::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "server is busy, retry shortly".into(),
            ),
            AppError::OverMemoryBudget => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "source image needs more memory than MEMORY_BUDGET_BYTES allows".into(),
            ),
            AppError::Optimize(m, status) => (*status, m.clone()),
            AppError::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into()),
        }
    }

    pub fn into_response(self) -> Response<Body> {
        let (status, message) = self.status_and_message();
        let mut resp = Response::new(Body::from(
            serde_json::json!({ "error": message }).to_string(),
        ));
        *resp.status_mut() = status;
        let h = resp.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        h.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        if matches!(self, AppError::Busy) {
            h.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        resp
    }
}
