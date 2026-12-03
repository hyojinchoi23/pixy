use pixy_core::{
    cli::setup::setup_cli,
    core::{session_environment::SessionEnvironment, slash_commands::builtin_slash_commands},
};

#[test]
fn marks_the_session_environment_for_child_processes() {
    let environment = setup_cli(SessionEnvironment::new("/work", "/home", |_| None));
    assert_eq!(environment.env("PI_CODING_AGENT").as_deref(), Some("true"));
    assert_eq!(environment.env("AI_AGENT").as_deref(), Some("pi"));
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
    assert_eq!(commands.len(), 24);
}
