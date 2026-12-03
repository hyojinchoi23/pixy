use std::{io::BufReader, path::PathBuf, sync::Arc};

use pixy_ai::{
    auth::context::EnvContext,
    cli::{AUTH_FILE, CliContext, run},
    providers::all::builtin_providers,
};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let context = CliContext {
        providers: builtin_providers(Arc::new(EnvContext::new(|_: &str| None, None))),
        input: Box::new(BufReader::new(std::io::stdin())),
        output: Box::new(std::io::stdout()),
        auth_file: PathBuf::from(AUTH_FILE),
    };
    if let Err(message) = run(&args, context).await {
        eprintln!("Error: {message}");
        std::process::exit(1);
    }
}
