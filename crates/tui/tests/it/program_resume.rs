use std::collections::HashMap;

use pixy_tui::program_resume::{
    ProgramResumeCommand, ProgramResumeSender, format_program_resume, format_program_resume_clear,
    take_program_resume_token,
};

fn sender() -> ProgramResumeSender {
    ProgramResumeSender {
        token: "dummy-token-replace-me".into(),
        pid: 74877,
        time: 1795543200.0,
    }
}

fn command(argv: &[&str], cwd: Option<&str>) -> ProgramResumeCommand {
    ProgramResumeCommand {
        argv: argv.iter().map(|arg| (*arg).to_string()).collect(),
        cwd: cwd.map(str::to_string),
    }
}

#[test]
fn matches_the_specs_neovim_example() {
    assert_eq!(
        format_program_resume(
            &command(
                &[
                    "nvim",
                    "-S",
                    "/home/user/.local/state/nvim/sessions/8f2c1d.vim"
                ],
                None
            ),
            &sender()
        )
        .as_deref(),
        Some(
            "\x1b]7577;pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b\x1b\\"
        )
    );
}

#[test]
fn matches_the_specs_lazygit_example_with_a_cwd() {
    assert_eq!(
        format_program_resume(
            &command(&["lazygit"], Some("/home/user/src/project")),
            &sender()
        )
        .as_deref(),
        Some(
            "\x1b]7577;pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1\x1b\\"
        )
    );
}

#[test]
fn matches_the_specs_wrapper_example() {
    let wrapper_sender = ProgramResumeSender {
        pid: 90412,
        ..sender()
    };
    assert_eq!(
        format_program_resume(
            &command(&["resume-wrap", "ssh", "devbox"], None),
            &wrapper_sender
        )
        .as_deref(),
        Some(
            "\x1b]7577;pid=90412:time=1795543200:argv=cmVzdW1lLXdyYXA=,c3No,ZGV2Ym94:mac=e76149d0ba54a83570ffab0583867dacdfa23928ba9d18604f0badea88b62b65\x1b\\"
        )
    );
}

#[test]
fn keeps_empty_arguments_after_the_program() {
    let sequence = format_program_resume(&command(&["pi", ""], None), &sender()).unwrap();
    assert!(sequence.contains(":argv=cGk=,:mac="));
}

#[test]
fn returns_undefined_for_commands_the_protocol_cannot_carry() {
    let many: Vec<&str> = std::iter::once("pi")
        .chain(std::iter::repeat_n("x", 64))
        .collect();
    let long = "x".repeat(2048);
    let unreportable = [
        command(&[], None),
        command(&[""], None),
        command(&["./run.sh"], None),
        command(&["bin/pi"], None),
        command(&["-pi"], None),
        command(&["pi", "line\nbreak"], None),
        command(&["pi", "c1\u{9b}control"], None),
        command(&["pi"], Some("project")),
        command(&["pi"], Some("/tmp/\x1b")),
        command(&many, None),
        command(&["pi", &long], None),
    ];
    for command in unreportable {
        assert_eq!(
            format_program_resume(&command, &sender()),
            None,
            "{command:?}"
        );
    }
    assert!(
        format_program_resume(&command(&["/usr/local/bin/pi"], Some("/")), &sender()).is_some()
    );
}

#[test]
fn matches_the_specs_neovim_clear_example() {
    assert_eq!(
        format_program_resume_clear(&sender()),
        "\x1b]7577;pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93\x1b\\"
    );
}

#[test]
fn returns_the_token_and_removes_it_from_the_environment() {
    let mut env = HashMap::from([
        ("OSC7577_TOKEN".to_string(), "abc".to_string()),
        ("PATH".to_string(), "/bin".to_string()),
    ]);
    assert_eq!(take_program_resume_token(&mut env).as_deref(), Some("abc"));
    assert_eq!(
        env,
        HashMap::from([("PATH".to_string(), "/bin".to_string())])
    );
}

#[test]
fn treats_a_missing_or_empty_token_as_no_support() {
    let mut env = HashMap::from([("OSC7577_TOKEN".to_string(), String::new())]);
    assert_eq!(take_program_resume_token(&mut env), None);
    assert!(env.is_empty());
    assert_eq!(take_program_resume_token(&mut HashMap::new()), None);
}
