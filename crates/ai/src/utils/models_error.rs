pub use crate::auth::types::{AuthError as ModelsError, AuthErrorKind as ModelsErrorCode};

pub fn with_cause_detail(message: String, cause: Option<&str>) -> String {
    let Some(detail) = cause.map(str::trim).filter(|detail| !detail.is_empty()) else {
        return message;
    };
    if message.contains(detail) {
        return message;
    }
    format!("{message}: {detail}")
}
