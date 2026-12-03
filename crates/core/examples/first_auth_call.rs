#[path = "first_auth_call/run.rs"]
mod run;

fn main() -> std::process::ExitCode {
    run::run(
        std::env::args_os().skip(1),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    )
}
