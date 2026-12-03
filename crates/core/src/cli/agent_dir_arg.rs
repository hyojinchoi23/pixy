use std::{io, path::Path};

use crate::{core::session_environment::SessionEnvironment, utils::paths::resolve_path};

#[derive(Debug, PartialEq, Eq)]
pub struct AgentDirArg {
    pub args: Vec<String>,
    pub agent_dir: Option<String>,
}

pub fn apply_agent_dir_arg(
    args: &[impl AsRef<str>],
    environment: &mut SessionEnvironment,
) -> io::Result<AgentDirArg> {
    let mut args = args.iter().map(AsRef::as_ref);
    let mut rest = Vec::new();
    let mut agent_dir = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            rest.push(arg.to_owned());
            rest.extend(args.map(str::to_owned));
            break;
        }
        if arg == "--agent-dir" {
            let value = args
                .next()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--agent-dir requires a directory",
                    )
                })?;
            agent_dir = Some(value.to_owned());
        } else {
            rest.push(arg.to_owned());
        }
    }
    if let Some(dir) = &agent_dir {
        let dir = resolve_path(Path::new(dir), environment)?;
        environment.set_agent_dir(dir);
    }
    Ok(AgentDirArg {
        args: rest,
        agent_dir,
    })
}
