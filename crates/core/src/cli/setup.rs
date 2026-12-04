use pixy_identity::product_env::{ChildMetadata, current_env_name, serialize_child_env};

use crate::core::session_environment::SessionEnvironment;

/// `setupCli`: the original marks its own process environment so child processes know they run
/// under the agent. The port applies the same variables to the session environment instead of
/// the process (P2).
pub fn setup_cli(environment: SessionEnvironment) -> SessionEnvironment {
    let vars = serialize_child_env(ChildMetadata::Cli, current_env_name);
    let overrides: Vec<_> = vars
        .iter()
        .filter_map(|(name, value)| Some((name.as_ref(), value.as_deref()?)))
        .collect();
    environment.with_env_overrides(&overrides)
}
