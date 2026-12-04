use pixy_core::{
    cli::setup::setup_cli,
    core::{session_environment::SessionEnvironment, slash_commands::builtin_slash_commands},
};
use pixy_identity::{CLI_AI_AGENT_VALUE, CLI_CODING_AGENT_VALUE, ENV_AI_AGENT, ENV_CODING_AGENT};

#[test]
fn marks_the_session_environment_for_child_processes() {
    let environment = setup_cli(SessionEnvironment::new("/work", "/home", |_| None));
    assert_eq!(
        environment.env_vars(),
        [
            (ENV_AI_AGENT.to_owned(), CLI_AI_AGENT_VALUE.to_owned()),
            (
                ENV_CODING_AGENT.to_owned(),
                CLI_CODING_AGENT_VALUE.to_owned()
            ),
        ]
    );
}

#[test]
fn lists_the_builtin_commands_with_the_app_name() {
    let commands = builtin_slash_commands("pixy");
    assert_eq!(
        commands.first().map(|command| command.name),
        Some("settings")
    );
    let quit = commands.last().expect("quit");
    assert_eq!(
        (quit.name, quit.description.as_str()),
        ("quit", "Quit pixy")
    );
    assert_eq!(commands.len(), 23);
    assert!(!commands.iter().any(|command| command.name == "share"));
}
