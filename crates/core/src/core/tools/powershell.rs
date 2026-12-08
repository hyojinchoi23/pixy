use std::{
    path::PathBuf,
    sync::{Arc, Weak},
};

use futures::future::BoxFuture;
use pixy_identity::{PROMPT_SESSION_ENVIRONMENT, TEMP_POWERSHELL_PREFIX};

use super::{
    SystemPromptContribution,
    bash::{
        BashExecError, BashOperations, BashToolOptions, ExecOptions, ExecOutcome,
        LocalShellOperations, ShellToolConfig, shell_tool_definition,
    },
};
use crate::{
    core::{
        agent_session::{
            bash_commands::BashCommands,
            shell_tasks::{ShellTaskProcess, ShellTasks},
        },
        extensions::types::ToolDefinition,
        session_environment::SessionEnvironment,
    },
    utils::{
        platform::HostPlatform,
        shell::{
            DetachedChildTracker, ProcessControl, ShellContext, SystemProcessControl,
            SystemShellProbe, get_power_shell_config,
        },
    },
};

const UTF8_OUTPUT_PREFIX: &str =
    "try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8 } catch {}\n";

pub const WINDOWS_POWERSHELL_EXIT_SUFFIX: &str = "\n;\nif ($?) { exit 0 }\nif (($LASTEXITCODE -eq 0) -and (\"$($Error[0].FullyQualifiedErrorId)\" -like \"NativeCommandError*\")) { exit 0 }\nexit 1";

pub const POWERSHELL_TOOL_SYSTEM_PROMPT_CONTRIBUTION: SystemPromptContribution =
    SystemPromptContribution {
        snippet: "Execute PowerShell commands",
        guidelines: &[PROMPT_SESSION_ENVIRONMENT],
    };

pub type PowerShellToolOptions = BashToolOptions;

pub type PowerShellResolver = Arc<
    dyn Fn(
            &SessionEnvironment,
        ) -> Result<crate::utils::shell::ShellConfig, crate::utils::shell::ShellError>
        + Send
        + Sync,
>;

fn is_windows_power_shell(shell: &str) -> bool {
    shell
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|name| name.to_lowercase() == "powershell.exe")
}

/// The command as the shell receives it: the UTF-8 output switch in front and, for Windows PowerShell, the
/// exit-code suffix behind.
pub fn power_shell_command(shell: &str, command: &str) -> String {
    let suffix = if is_windows_power_shell(shell) && !command.ends_with('`') {
        WINDOWS_POWERSHELL_EXIT_SUFFIX
    } else {
        ""
    };
    format!("{UTF8_OUTPUT_PREFIX}{command}{suffix}")
}

#[derive(Clone)]
pub struct LocalPowerShellOperations {
    environment: SessionEnvironment,
    resolve_shell_config: PowerShellResolver,
    platform: HostPlatform,
    process_control: Arc<dyn ProcessControl>,
    detached_children: Arc<DetachedChildTracker>,
}

impl LocalPowerShellOperations {
    pub fn new(environment: SessionEnvironment) -> Self {
        Self::with_resolver(
            environment,
            Arc::new(|environment| {
                get_power_shell_config(&ShellContext {
                    platform: HostPlatform::current(),
                    environment,
                    probe: &SystemShellProbe::for_session(environment),
                })
            }),
        )
    }

    pub fn with_resolver(
        environment: SessionEnvironment,
        resolve_shell_config: PowerShellResolver,
    ) -> Self {
        Self {
            environment,
            resolve_shell_config,
            platform: HostPlatform::current(),
            process_control: Arc::new(SystemProcessControl),
            detached_children: Arc::new(DetachedChildTracker::default()),
        }
    }

    pub fn with_detached_children(mut self, tracker: Arc<DetachedChildTracker>) -> Self {
        self.detached_children = tracker;
        self
    }
}

impl LocalPowerShellOperations {
    async fn run(
        self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
        process: Option<Arc<ShellTaskProcess>>,
    ) -> Result<ExecOutcome, BashExecError> {
        let shell_config = (self.resolve_shell_config)(&self.environment)
            .map_err(|error| BashExecError::Failed(error.0))?;
        let command = power_shell_command(&shell_config.shell, &command);
        let operations = LocalShellOperations::new(
            "PowerShell",
            self.environment,
            Arc::new(move |_| Ok(shell_config.clone())),
        )
        .with_platform(self.platform)
        .with_process_control(self.process_control)
        .with_detached_children(self.detached_children);
        match process {
            Some(process) => {
                operations
                    .exec_with_task_process(command, cwd, options, process)
                    .await
            }
            None => operations.exec(command, cwd, options).await,
        }
    }
}

impl BashOperations for LocalPowerShellOperations {
    fn exec(
        &self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
    ) -> BoxFuture<'static, Result<ExecOutcome, BashExecError>> {
        Box::pin(self.clone().run(command, cwd, options, None))
    }

    fn exec_with_task_process(
        &self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
        process: Arc<ShellTaskProcess>,
    ) -> BoxFuture<'static, Result<ExecOutcome, BashExecError>> {
        Box::pin(self.clone().run(command, cwd, options, Some(process)))
    }
}

fn local_power_shell_operations(
    environment: &SessionEnvironment,
    options: &BashToolOptions,
) -> Arc<dyn BashOperations> {
    let mut operations = LocalPowerShellOperations::new(environment.clone());
    if let Some(tracker) = &options.detached_children {
        operations = operations.with_detached_children(tracker.clone());
    }
    Arc::new(operations)
}

pub fn create_power_shell_tool_definition(
    options: Option<&PowerShellToolOptions>,
) -> ToolDefinition {
    power_shell_tool_definition(options, None, Weak::new())
}

pub(crate) fn power_shell_tool_definition(
    options: Option<&PowerShellToolOptions>,
    commands: Option<Arc<BashCommands>>,
    tasks: Weak<ShellTasks>,
) -> ToolDefinition {
    shell_tool_definition(
        &ShellToolConfig {
            name: "powershell",
            label: "powershell",
            shell_name: "PowerShell",
            contribution: POWERSHELL_TOOL_SYSTEM_PROMPT_CONTRIBUTION,
            temp_file_prefix: TEMP_POWERSHELL_PREFIX,
            local_operations: local_power_shell_operations,
        },
        options,
        commands,
        tasks,
    )
}
