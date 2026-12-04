pub use crate::auth::types::{AuthError as ModelsError, AuthErrorKind as ModelsErrorCode};

pub fn with_cause_detail(message: String, cause: Option<&str>) -> String {
    match cause.and_then(|cause| super::error_body::separate_detail(&message, cause)) {
        Some(detail) => format!("{message}: {detail}"),
        None => message,
    }
}
