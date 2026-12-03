use std::path::{Path, PathBuf};

use futures::future::BoxFuture;

use crate::{
    cli::args::Args,
    core::{
        session_environment::SessionEnvironment,
        session_manager::{NewSessionOptions, SessionListScope, SessionSource, SessionStorage},
    },
    main::console::{Console, Style},
};

pub type LineReader = Box<dyn FnOnce() -> BoxFuture<'static, Option<String>> + Send>;

enum Resolved {
    Path(PathBuf),
    Local(PathBuf),
    Global { path: PathBuf, cwd: PathBuf },
    NotFound,
}

fn is_session_path(argument: &str) -> bool {
    argument.contains('/') || argument.contains('\\') || argument.ends_with(".jsonl")
}

fn find_local_by_exact_id(
    environment: &SessionEnvironment,
    id: &str,
    session_dir: Option<&Path>,
) -> Option<PathBuf> {
    environment
        .session_storage()
        .find_by_id(environment, id, session_dir)
        .ok()
        .flatten()
}

async fn resolve_session_path(
    argument: &str,
    environment: &SessionEnvironment,
    session_dir: Option<&Path>,
) -> Result<Resolved, String> {
    if is_session_path(argument) {
        let path = crate::utils::paths::resolve_path(Path::new(argument), environment)
            .map_err(|error| error.to_string())?;
        return Ok(Resolved::Path(path));
    }
    if let Some(path) = find_local_by_exact_id(environment, argument, session_dir) {
        return Ok(Resolved::Local(path));
    }
    let storage = environment.session_storage();
    let local = storage
        .list(
            environment,
            session_dir,
            SessionListScope::CurrentCwd,
            None,
            None,
        )
        .await
        .map_err(|error| error.to_string())?;
    if let Some(found) = local
        .iter()
        .find(|session| session.id.starts_with(argument))
    {
        return Ok(Resolved::Local(found.path.clone()));
    }
    let all = storage
        .list(environment, session_dir, SessionListScope::All, None, None)
        .await
        .map_err(|error| error.to_string())?;
    let found = all
        .iter()
        .find(|session| session.id == argument)
        .or_else(|| all.iter().find(|session| session.id.starts_with(argument)));
    Ok(match found {
        Some(found) => Resolved::Global {
            path: found.path.clone(),
            cwd: found.cwd.clone(),
        },
        None => Resolved::NotFound,
    })
}

fn open_session(
    environment: &SessionEnvironment,
    source: SessionSource<'_>,
) -> crate::core::session_manager::SessionResult<Box<dyn SessionStorage>> {
    environment
        .session_storage()
        .open_session(environment, source)
}

fn fail(console: &Console, message: &str) -> i32 {
    console.error_line(Style::Red, message);
    1
}

fn session_error(console: &Console, error: impl std::fmt::Display) -> i32 {
    fail(console, &format!("Error: {error}"))
}

pub struct SessionRequest<'a> {
    pub parsed: &'a Args,
    pub environment: &'a SessionEnvironment,
    pub session_dir: Option<&'a Path>,
    pub console: &'a Console,
    pub read_line: LineReader,
}

/// Opens, forks or creates the session the arguments ask for. The second value is the file a fork
/// wrote, so a caller that hands the call over can take it back.
pub async fn create_session_manager(
    request: SessionRequest<'_>,
) -> Result<(Box<dyn SessionStorage>, Option<PathBuf>), i32> {
    let manager = select_session(request).await?;
    Ok(manager)
}

async fn select_session(
    request: SessionRequest<'_>,
) -> Result<(Box<dyn SessionStorage>, Option<PathBuf>), i32> {
    let SessionRequest {
        parsed,
        environment,
        session_dir,
        console,
        read_line,
    } = request;
    let new_options = || NewSessionOptions {
        id: parsed.session_id.clone(),
        ..Default::default()
    };
    let plain =
        |result: Result<Box<dyn SessionStorage>, i32>| result.map(|manager| (manager, None));
    let forked = |result: Result<Box<dyn SessionStorage>, i32>| {
        result.map(|manager| {
            let file = manager.get_session_file().map(Path::to_owned);
            (manager, file)
        })
    };
    if parsed.no_session || parsed.help || parsed.list_models.is_some() {
        return plain(
            open_session(
                environment,
                SessionSource::Memory {
                    options: new_options(),
                    entries: Vec::new(),
                },
            )
            .map_err(|error| session_error(console, error)),
        );
    }
    if let Some(fork) = parsed.fork.as_deref().filter(|fork| !fork.is_empty()) {
        if let Some(id) = parsed.session_id.as_deref()
            && find_local_by_exact_id(environment, id, session_dir).is_some()
        {
            return Err(fail(
                console,
                &format!("Session already exists with id '{id}'"),
            ));
        }
        let resolved = resolve_session_path(fork, environment, session_dir)
            .await
            .map_err(|message| fail(console, &format!("Error: {message}")))?;
        return match resolved {
            Resolved::Path(path) | Resolved::Local(path) | Resolved::Global { path, .. } => {
                forked(fork_session(
                    console,
                    environment,
                    &path,
                    session_dir,
                    parsed.session_id.clone(),
                ))
            }
            Resolved::NotFound => Err(fail(
                console,
                &format!("No session found matching '{fork}'"),
            )),
        };
    }
    if let Some(session) = parsed
        .session
        .as_deref()
        .filter(|session| !session.is_empty())
    {
        let resolved = resolve_session_path(session, environment, session_dir)
            .await
            .map_err(|message| fail(console, &format!("Error: {message}")))?;
        return match resolved {
            Resolved::Path(path) | Resolved::Local(path) => plain(
                open_session(
                    environment,
                    SessionSource::Open {
                        path: &path,
                        directory: session_dir,
                        cwd_override: None,
                    },
                )
                .map_err(|error| session_error(console, error)),
            ),
            Resolved::Global { path, cwd } => {
                console.log(&console.out(
                    Style::Yellow,
                    &format!("Session found in different project: {}", cwd.display()),
                ));
                let _ =
                    console.write_stdout_raw("Fork this session into current directory? [y/N] ");
                let answer = read_line().await.unwrap_or_default().to_lowercase();
                if answer != "y" && answer != "yes" {
                    console.log(&console.out(Style::Dim, "Aborted."));
                    return Err(0);
                }
                forked(fork_session(console, environment, &path, session_dir, None))
            }
            Resolved::NotFound => Err(fail(
                console,
                &format!("No session found matching '{session}'"),
            )),
        };
    }
    if parsed.continue_session {
        return plain(
            open_session(
                environment,
                SessionSource::ContinueRecent {
                    directory: session_dir,
                },
            )
            .map_err(|error| session_error(console, error)),
        );
    }
    if let Some(id) = parsed.session_id.as_deref() {
        if let Some(path) = find_local_by_exact_id(environment, id, session_dir) {
            return plain(
                open_session(
                    environment,
                    SessionSource::Open {
                        path: &path,
                        directory: session_dir,
                        cwd_override: None,
                    },
                )
                .map_err(|error| session_error(console, error)),
            );
        }
        console.error_line(
            Style::Yellow,
            &format!(
                "Warning: No project session found with id '{id}'; creating a new session with that id."
            ),
        );
    }
    plain(
        open_session(
            environment,
            SessionSource::Create {
                directory: session_dir,
                options: new_options(),
            },
        )
        .map_err(|error| session_error(console, error)),
    )
}

pub fn fork_session(
    console: &Console,
    environment: &SessionEnvironment,
    source: &Path,
    session_dir: Option<&Path>,
    id: Option<String>,
) -> Result<Box<dyn SessionStorage>, i32> {
    open_session(
        environment,
        SessionSource::Fork {
            path: source,
            directory: session_dir,
            options: NewSessionOptions {
                id,
                ..Default::default()
            },
        },
    )
    .map_err(|error| session_error(console, error))
}
