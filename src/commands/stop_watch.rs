//! A stopped guest can still answer SSH through a retained machine. The
//! provider is authoritative even when an attachment keeps its pipes open.
use crate::{
    Context,
    error::AppError,
    paths::Paths,
    provider::{Provider, SandboxState},
    state::Member,
};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

fn observed(provider: &dyn Provider, id: &str) -> Option<String> {
    let state = provider.get(id).ok()?.state;
    matches!(state, SandboxState::Stopping | SandboxState::Stopped)
        .then(|| format!("the sandbox stopped under the command ({id}, state {state})"))
}

pub(super) fn stopped_under_command(ctx: &Context, member: &Member) -> Option<AppError> {
    let provider = super::open_provider(ctx).ok()?;
    observed(provider.as_ref(), member.id.as_deref()?).map(|m| AppError::new("sandbox_stopped", m))
}

#[derive(Default)]
pub(super) struct StopWatch {
    // Dropping the watch wakes the thread immediately.
    armed: OnceLock<mpsc::Sender<()>>,
    reason: Arc<OnceLock<String>>,
}

impl StopWatch {
    pub fn arm(&self, paths: &Paths, id: &str) {
        self.armed.get_or_init(|| {
            let (stop, receiver) = mpsc::channel();
            let reason = self.reason.clone();
            let paths = paths.clone();
            let id = id.to_owned();
            std::thread::spawn(move || {
                let mut provider = None;
                while matches!(
                    receiver.recv_timeout(Duration::from_secs(30)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    if provider.is_none() {
                        provider = crate::pool::lease::open_provider(&paths).ok();
                    }
                    if let Some(message) = provider.as_deref().and_then(|p| observed(p, &id)) {
                        let _ = reason.set(message);
                        break;
                    }
                }
            });
            stop
        });
    }
    pub fn stopped(&self) -> bool {
        self.reason.get().is_some()
    }
    pub fn error(&self) -> Option<AppError> {
        self.reason
            .get()
            .map(|m| AppError::new("sandbox_stopped", m))
    }
    pub fn check_child(&self, child: &mut std::process::Child) -> Result<(), AppError> {
        if let Some(error) = self.error() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(())
    }
}
