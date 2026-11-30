//! RFC 7807 problem responses, the same shape `core` returns.
//!
//! One error rendering for every service, because a client that has to parse five error
//! shapes writes five parsers and tests none of them. The `type` URIs are the contract's,
//! not invented here.
//!
//! Geodata's set is smaller than `core`'s — there is no second factor and no
//! re-authentication here — and it adds two the identity service never needs:
//! `PayloadTooLarge` for a declared upload over the ceiling, and `Unprocessable` for a
//! request that is well formed but cannot be carried out.

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// The problem classes this service can return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemType {
    /// The request body or a parameter was not acceptable.
    ValidationFailed,
    /// No credential, or one that did not verify.
    Unauthorized,
    /// Authenticated, but not allowed: the audience is wrong or the scope is missing.
    Forbidden,
    /// Nothing at that address.
    NotFound,
    /// The operation conflicts with the current state.
    Conflict,
    /// Well formed and understood, and it cannot be done — an unsupported format, a
    /// programme the pipeline cannot import into.
    Unprocessable,
    /// A declared size over the ceiling.
    PayloadTooLarge,
    /// A dependency this deployment needs is not configured or not reachable — object
    /// storage with no credential, for instance. Distinct from `Internal`: the service is
    /// working, and an operator has something to apply.
    Unavailable,
    /// This service failed. Should be rare enough to be a bug report.
    Internal,
}

impl ProblemType {
    /// The `type` URI. These strings are asserted against the contract by the contract
    /// checks, so changing one is a contract change, not a refactor.
    #[must_use]
    pub fn uri(self) -> &'static str {
        match self {
            Self::ValidationFailed => "about:blank#validation-failed",
            Self::Unauthorized => "about:blank#unauthorized",
            Self::Forbidden => "about:blank#forbidden",
            Self::NotFound => "about:blank#not-found",
            Self::Conflict => "about:blank#conflict",
            Self::Unprocessable => "about:blank#unprocessable",
            Self::PayloadTooLarge => "about:blank#upload-too-large",
            Self::Unavailable => "about:blank#unavailable",
            Self::Internal => "about:blank#internal",
        }
    }

    /// The status code.
    #[must_use]
    pub fn status(self) -> StatusCode {
        match self {
            Self::ValidationFailed => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Conflict => StatusCode::CONFLICT,
            Self::Unprocessable => StatusCode::UNPROCESSABLE_ENTITY,
            Self::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The stable title for the class.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::ValidationFailed => "Request validation failed",
            Self::Unauthorized => "Not authenticated",
            Self::Forbidden => "Forbidden",
            Self::NotFound => "Not found",
            Self::Conflict => "Conflict",
            Self::Unprocessable => "Cannot be carried out",
            Self::PayloadTooLarge => "Upload exceeds the ceiling",
            Self::Unavailable => "A dependency is not available",
            Self::Internal => "Internal error",
        }
    }
}

/// A problem response.
#[derive(Debug, Serialize)]
pub struct Problem {
    /// The class URI.
    #[serde(rename = "type")]
    pub problem_type: &'static str,
    /// The stable title.
    pub title: &'static str,
    /// The status code.
    pub status: u16,
    /// What went wrong, in a sentence a support person can read.
    pub detail: String,
    /// The request id, so a log line and a report can be joined.
    #[serde(rename = "requestId", skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

impl Problem {
    /// Builds a problem of `kind` with a detail message.
    #[must_use]
    pub fn new(kind: ProblemType, detail: impl Into<String>) -> Self {
        Self {
            problem_type: kind.uri(),
            title: kind.title(),
            status: kind.status().as_u16(),
            detail: detail.into(),
            request_id: None,
        }
    }

    /// The status code, for callers that need to branch on it.
    #[must_use]
    pub fn status_code(&self) -> StatusCode {
        StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let status = self.status_code();
        match serde_json::to_vec(&self) {
            Ok(body) => {
                let mut response = (status, body).into_response();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/problem+json"),
                );
                response
            }
            Err(error) => {
                tracing::error!(%error, "rendering a problem response");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_type_uris_match_the_contract() {
        // The contract lists these under `Problem`; a new one here without a contract
        // change is an error shape a client cannot have heard of.
        for (kind, uri, status) in [
            (
                ProblemType::ValidationFailed,
                "about:blank#validation-failed",
                400,
            ),
            (ProblemType::Unauthorized, "about:blank#unauthorized", 401),
            (ProblemType::Forbidden, "about:blank#forbidden", 403),
            (ProblemType::NotFound, "about:blank#not-found", 404),
            (ProblemType::Conflict, "about:blank#conflict", 409),
            (
                ProblemType::PayloadTooLarge,
                "about:blank#upload-too-large",
                413,
            ),
            (ProblemType::Unprocessable, "about:blank#unprocessable", 422),
            (ProblemType::Internal, "about:blank#internal", 500),
        ] {
            assert_eq!(kind.uri(), uri);
            assert_eq!(kind.status().as_u16(), status, "{uri}");
        }
    }

    #[test]
    fn a_problem_renders_with_the_shared_content_type() {
        let response = Problem::new(ProblemType::Conflict, "already mutating").into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/problem+json"
        );
    }
}
