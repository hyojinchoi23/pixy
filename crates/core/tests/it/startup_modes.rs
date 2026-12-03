use pixy_core::{
    core::session_environment::SessionEnvironment,
    main::{
        AppMode,
        ManagementCommand::*,
        StartupMode::{self, *},
        resolve_startup_mode,
    },
};

const INTERACTIVE: StartupMode = Run(AppMode::Interactive);
const PRINT: StartupMode = Run(AppMode::Print);
const RPC: StartupMode = Run(AppMode::Rpc);
const JSON: StartupMode = Run(AppMode::Json);

#[test]
fn startup_modes_match_pi_across_argv_and_tty_combinations() {
    let cases: &[(&[&str], [StartupMode; 4])] = &[
        (&[], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (&["hello"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (&["-p"], [PRINT, PRINT, PRINT, PRINT]),
        (&["--print", "---\nhello"], [PRINT, PRINT, PRINT, PRINT]),
        (&["--mode", "text"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (&["--mode", "json"], [JSON, JSON, JSON, JSON]),
        (&["--mode", "rpc"], [RPC, RPC, RPC, RPC]),
        (&["--mode", "rpc", "-p"], [RPC, RPC, RPC, RPC]),
        (&["--mode", "json", "-p"], [JSON, JSON, JSON, JSON]),
        (
            &["--mode", "rpc", "--mode", "json"],
            [JSON, JSON, JSON, JSON],
        ),
        (&["--mode", "json", "--mode", "rpc"], [RPC, RPC, RPC, RPC]),
        (&["--", "-p"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (&["--", "--mode", "rpc"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (&["--", "--help"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (&["--", "auth"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (&["--", "@config.txt"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (&["--model", "-p"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (
            &["--system-prompt", "--help"],
            [INTERACTIVE, PRINT, PRINT, PRINT],
        ),
        (
            &["--model", "--mode", "rpc"],
            [INTERACTIVE, PRINT, PRINT, PRINT],
        ),
        (&["--model", "--", "-p"], [PRINT, PRINT, PRINT, PRINT]),
        (
            &["--no-such-flag=--help"],
            [INTERACTIVE, PRINT, PRINT, PRINT],
        ),
        (
            &["--no-such-flag", "auth"],
            [INTERACTIVE, PRINT, PRINT, PRINT],
        ),
        (&["--help"], [Help, Help, Help, Help]),
        (&["-h"], [Help, Help, Help, Help]),
        (&["--help", "--mode", "rpc"], [Help, Help, Help, Help]),
        (&["--help", "-p"], [Help, Help, Help, Help]),
        (&["-p", "--help"], [Help, Help, Help, Help]),
        (
            &["--list-models"],
            [ListModels, ListModels, ListModels, ListModels],
        ),
        (
            &["--list-models", "sonnet"],
            [ListModels, ListModels, ListModels, ListModels],
        ),
        (&["--list-models", "--help"], [Help, Help, Help, Help]),
        (&["-v", "--help"], [Version, Version, Version, Version]),
        (
            &["--export", "source.jsonl", "output.html"],
            [Export, Export, Export, Export],
        ),
        (&["--export", ""], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (
            &["--mode", "bad", "--version"],
            [InvalidArgs, InvalidArgs, InvalidArgs, InvalidArgs],
        ),
        (
            &["--mode", "--help"],
            [InvalidArgs, InvalidArgs, InvalidArgs, InvalidArgs],
        ),
        (
            &["--mode", "rpc", "@a"],
            [InvalidArgs, InvalidArgs, InvalidArgs, InvalidArgs],
        ),
        (
            &["--mode", "rpc", "--", "@a"],
            [InvalidArgs, InvalidArgs, InvalidArgs, InvalidArgs],
        ),
        (
            &["auth", "--mode", "json"],
            [
                Management(Auth),
                Management(Auth),
                Management(Auth),
                Management(Auth),
            ],
        ),
        (
            &["install", "-h"],
            [
                Management(Install),
                Management(Install),
                Management(Install),
                Management(Install),
            ],
        ),
        (
            &["remove"],
            [
                Management(Remove),
                Management(Remove),
                Management(Remove),
                Management(Remove),
            ],
        ),
        (
            &["uninstall"],
            [
                Management(Remove),
                Management(Remove),
                Management(Remove),
                Management(Remove),
            ],
        ),
        (
            &["list"],
            [
                Management(List),
                Management(List),
                Management(List),
                Management(List),
            ],
        ),
        (
            &["update"],
            [
                Management(Update),
                Management(Update),
                Management(Update),
                Management(Update),
            ],
        ),
        (
            &["config", "--help"],
            [
                Management(Config),
                Management(Config),
                Management(Config),
                Management(Config),
            ],
        ),
        (
            &["mcp"],
            [
                Management(Mcp),
                Management(Mcp),
                Management(Mcp),
                Management(Mcp),
            ],
        ),
        (
            &["--agent-dir", "~/custom", "auth", "check"],
            [
                Management(Auth),
                Management(Auth),
                Management(Auth),
                Management(Auth),
            ],
        ),
        (
            &["--agent-dir", "work", "--mode", "json"],
            [JSON, JSON, JSON, JSON],
        ),
        (
            &["--", "--agent-dir", "auth"],
            [INTERACTIVE, PRINT, PRINT, PRINT],
        ),
        (&["-p", "install"], [PRINT, PRINT, PRINT, PRINT]),
        (&["message", "config"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (&["--model", "mcp"], [INTERACTIVE, PRINT, PRINT, PRINT]),
        (
            &["--fork", "abc", "--no-session", "--help"],
            [InvalidArgs, InvalidArgs, InvalidArgs, InvalidArgs],
        ),
        (
            &["--fork", "abc", "--session", "def"],
            [InvalidArgs, InvalidArgs, InvalidArgs, InvalidArgs],
        ),
        (
            &["--fork", "abc", "--session-id", "x-y"],
            [INTERACTIVE, PRINT, PRINT, PRINT],
        ),
        (
            &["--session-id", "abc", "--continue"],
            [InvalidArgs, InvalidArgs, InvalidArgs, InvalidArgs],
        ),
        (
            &["--session-id", "a_b.c-d", "--list-models"],
            [ListModels, ListModels, ListModels, ListModels],
        ),
        (
            &["--session-id", "_bad", "--help"],
            [InvalidArgs, InvalidArgs, InvalidArgs, InvalidArgs],
        ),
    ];
    let terminals = [(true, true), (true, false), (false, true), (false, false)];
    for (argv, expected) in cases {
        for ((stdin, stdout), expected) in terminals.into_iter().zip(expected) {
            let environment =
                SessionEnvironment::new("/work", "/home", |_| None).with_tty(stdin, stdout);
            assert_eq!(
                &resolve_startup_mode(argv, &environment).unwrap(),
                expected,
                "{argv:?}, stdin TTY={stdin}, stdout TTY={stdout}"
            );
        }
    }
}
