use pixy_core::{
    cli::agent_dir_arg::{AgentDirArg, apply_agent_dir_arg},
    config::ENV_AGENT_DIR,
    core::session_environment::SessionEnvironment,
};
use tempfile::TempDir;

fn take(args: &[&str], environment: &mut SessionEnvironment) -> AgentDirArg {
    apply_agent_dir_arg(args, environment).unwrap()
}

#[test]
fn returns_the_arguments_unchanged_and_leaves_the_variable_alone_without_agent_dir() {
    let dir = TempDir::new().unwrap();
    let mut environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let result = take(&["--session", "abc"], &mut environment);
    assert_eq!(result.args, ["--session", "abc"]);
    assert_eq!(result.agent_dir, None);
    assert_eq!(environment.env(ENV_AGENT_DIR), None);
}

#[test]
fn takes_the_flag_out_in_any_position_so_subcommands_still_come_first() {
    let dir = TempDir::new().unwrap();
    let mut environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let result = take(
        &["--agent-dir", "/tmp/agent", "install", "npm:foo"],
        &mut environment,
    );
    assert_eq!(result.args, ["install", "npm:foo"]);
    assert_eq!(result.agent_dir.as_deref(), Some("/tmp/agent"));
    let result = take(
        &["--session", "abc", "--agent-dir", "/tmp/agent"],
        &mut environment,
    );
    assert_eq!(result.args, ["--session", "abc"]);
    assert_eq!(result.agent_dir.as_deref(), Some("/tmp/agent"));
}

#[test]
fn sets_the_variable_to_the_last_agent_dir() {
    let dir = TempDir::new().unwrap();
    let mut environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    take(
        &["--agent-dir", "/agent-a", "--agent-dir", "/agent-b"],
        &mut environment,
    );
    let expected = environment
        .cwd()
        .ancestors()
        .last()
        .unwrap()
        .join("agent-b");
    assert_eq!(environment.env(ENV_AGENT_DIR).as_deref(), expected.to_str());
}

#[test]
fn sets_an_absolute_path_so_a_resume_command_does_not_depend_on_the_directory_it_runs_in() {
    let dir = TempDir::new().unwrap();
    let mut environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    take(&["--agent-dir", "relative/agent"], &mut environment);
    assert_eq!(
        environment.env(ENV_AGENT_DIR).as_deref(),
        environment.cwd().join("relative").join("agent").to_str()
    );
    take(&["--agent-dir", "~/custom-agent"], &mut environment);
    assert_eq!(
        environment.env(ENV_AGENT_DIR).as_deref(),
        environment.home_dir().join("custom-agent").to_str()
    );
}

#[test]
fn leaves_arguments_after_double_dash_as_messages() {
    let dir = TempDir::new().unwrap();
    let mut environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let result = take(&["-p", "--", "--agent-dir", "/a"], &mut environment);
    assert_eq!(result.args, ["-p", "--", "--agent-dir", "/a"]);
    assert_eq!(result.agent_dir, None);
    assert_eq!(environment.env(ENV_AGENT_DIR), None);
}

#[test]
fn reports_a_missing_directory() {
    let dir = TempDir::new().unwrap();
    let mut environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    assert_eq!(
        apply_agent_dir_arg(&["--agent-dir"], &mut environment)
            .unwrap_err()
            .to_string(),
        "--agent-dir requires a directory"
    );
}
