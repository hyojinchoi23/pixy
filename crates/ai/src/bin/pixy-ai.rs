use std::{io::BufReader, path::PathBuf};

use pixy_ai::{
    cli::{AUTH_FILE, CliContext, EnvironmentSnapshot, environment_context, run},
    providers::all::builtin_providers,
};

#[allow(clippy::disallowed_methods, reason = "Capture binary startup state")]
fn snapshot() -> Option<EnvironmentSnapshot> {
    let cwd = std::env::current_dir().ok()?;
    let env = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    Some(EnvironmentSnapshot { env, cwd })
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(snapshot) = snapshot() else {
        eprintln!("Error: cannot read the current working directory");
        std::process::exit(1);
    };
    let context = CliContext {
        providers: builtin_providers(environment_context(snapshot)),
        input: Box::new(BufReader::new(std::io::stdin())),
        output: Box::new(std::io::stdout()),
        auth_file: PathBuf::from(AUTH_FILE),
    };
    if let Err(message) = run(&args, context).await {
        eprintln!("Error: {message}");
        std::process::exit(1);
    }
}
