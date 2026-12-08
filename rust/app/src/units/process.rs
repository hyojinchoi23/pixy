use std::sync::Arc;

use pixy_core::{
    core::session_environment::SessionEnvironment,
    modes::print_mode::{PrintModeProcess, ShutdownSignal},
    utils::{
        platform::HostPlatform,
        shell::{DetachedChildTracker, SystemProcessControl},
    },
};

pub struct RealProcess {
    pub detached_children: Arc<DetachedChildTracker>,
    pub environment: SessionEnvironment,
}

impl RealProcess {
    fn kill_children(&self) {
        self.detached_children.kill_all(
            HostPlatform::current(),
            &self.environment,
            &SystemProcessControl,
        );
    }
}

#[cfg(unix)]
impl PrintModeProcess for RealProcess {
    fn on_signal(
        &self,
        signal: ShutdownSignal,
        handler: Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn FnOnce() + Send> {
        use tokio::signal::unix::{SignalKind, signal as listen};
        let kind = match signal {
            ShutdownSignal::Sigterm => SignalKind::terminate(),
            ShutdownSignal::Sighup => SignalKind::hangup(),
        };
        let Ok(mut listener) = listen(kind) else {
            return Box::new(|| {});
        };
        let task = tokio::spawn(async move {
            while listener.recv().await.is_some() {
                handler();
            }
        });
        Box::new(move || task.abort())
    }

    fn exit(&self, code: i32) {
        std::process::exit(code);
    }

    fn kill_tracked_detached_children(&self) {
        self.kill_children();
    }
}

#[cfg(not(unix))]
impl PrintModeProcess for RealProcess {
    fn on_signal(
        &self,
        _signal: ShutdownSignal,
        _handler: Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn FnOnce() + Send> {
        Box::new(|| {})
    }

    fn exit(&self, code: i32) {
        std::process::exit(code);
    }

    fn kill_tracked_detached_children(&self) {
        self.kill_children();
    }
}
