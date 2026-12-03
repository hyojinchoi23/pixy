use std::{collections::HashSet, sync::Mutex, time::Duration};

use pixy_core::{
    core::session_environment::SessionEnvironment,
    utils::shell::{KillSignal, ProbeOutput, ProcessControl, ShellProbe},
};

pub type RunHandler = Box<dyn Fn(&str, &[&str]) -> ProbeOutput + Send + Sync>;

pub struct FakeProbe {
    pub existing: Mutex<Option<HashSet<String>>>,
    pub run_handler: RunHandler,
    pub runs: Mutex<Vec<(String, Vec<String>)>>,
}

impl FakeProbe {
    pub fn everything_exists() -> Self {
        Self {
            existing: Mutex::new(None),
            run_handler: Box::new(|_, _| ProbeOutput {
                status: Some(1),
                stdout: Some(String::new()),
            }),
            runs: Mutex::new(Vec::new()),
        }
    }

    pub fn only(paths: &[&str]) -> Self {
        let probe = Self::everything_exists();
        *probe.existing.lock().unwrap() =
            Some(paths.iter().map(|path| (*path).to_owned()).collect());
        probe
    }

    pub fn with_runs(
        mut self,
        handler: impl Fn(&str, &[&str]) -> ProbeOutput + Send + Sync + 'static,
    ) -> Self {
        self.run_handler = Box::new(handler);
        self
    }
}

impl ShellProbe for FakeProbe {
    fn path_exists(&self, path: &str) -> bool {
        self.existing
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|existing| existing.contains(path))
    }

    fn run(&self, program: &str, args: &[&str], _timeout: Duration) -> ProbeOutput {
        self.runs.lock().unwrap().push((
            program.to_owned(),
            args.iter().map(|arg| (*arg).to_owned()).collect(),
        ));
        (self.run_handler)(program, args)
    }
}

pub fn found(stdout: &str) -> ProbeOutput {
    ProbeOutput {
        status: Some(0),
        stdout: Some(stdout.to_owned()),
    }
}

pub fn not_found() -> ProbeOutput {
    ProbeOutput {
        status: Some(1),
        stdout: Some(String::new()),
    }
}

pub fn environment(variables: &[(&str, &str)]) -> SessionEnvironment {
    let variables: Vec<(String, String)> = variables
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    SessionEnvironment::new("/", "/home/test", move |name| {
        variables
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    })
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Call {
    Group(u32, KillSignal),
    Process(u32, KillSignal),
    SpawnTaskkill(String, Vec<String>),
    RunTaskkill(String, Vec<String>, Duration),
}

pub struct FakeControl {
    pub calls: Mutex<Vec<Call>>,
    pub fail: Box<dyn Fn(&Call) -> bool + Send + Sync>,
}

impl FakeControl {
    pub fn new(fail: impl Fn(&Call) -> bool + Send + Sync + 'static) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            fail: Box::new(fail),
        }
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn record(&self, call: Call) -> std::io::Result<()> {
        let failed = (self.fail)(&call);
        self.calls.lock().unwrap().push(call);
        if failed {
            Err(std::io::Error::other("failed"))
        } else {
            Ok(())
        }
    }
}

impl ProcessControl for FakeControl {
    fn signal_group(&self, pid: u32, signal: KillSignal) -> std::io::Result<()> {
        self.record(Call::Group(pid, signal))
    }

    fn signal_process(&self, pid: u32, signal: KillSignal) -> std::io::Result<()> {
        self.record(Call::Process(pid, signal))
    }

    fn spawn_taskkill(&self, taskkill: &str, args: &[String]) -> std::io::Result<()> {
        self.record(Call::SpawnTaskkill(taskkill.to_owned(), args.to_vec()))
    }

    fn run_taskkill(
        &self,
        taskkill: &str,
        args: &[String],
        timeout: Duration,
    ) -> std::io::Result<()> {
        self.record(Call::RunTaskkill(
            taskkill.to_owned(),
            args.to_vec(),
            timeout,
        ))
    }
}
