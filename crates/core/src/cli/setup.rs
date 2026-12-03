use crate::core::session_environment::SessionEnvironment;

/// `setupCli`: the original marks its own process environment so child processes know they run
/// under the agent. The port applies the same variables to the session environment instead of
/// the process (P2).
pub fn setup_cli(environment: SessionEnvironment) -> SessionEnvironment {
    environment.with_env_overrides(&[("PI_CODING_AGENT", "true"), ("AI_AGENT", "pi")])
}
