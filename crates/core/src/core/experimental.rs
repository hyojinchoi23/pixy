use crate::core::session_environment::SessionEnvironment;

pub fn are_experimental_features_enabled(environment: &SessionEnvironment) -> bool {
    environment.env("PI_EXPERIMENTAL").as_deref() == Some("1")
}
