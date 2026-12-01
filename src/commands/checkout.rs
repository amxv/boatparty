//! Serialize work on one member from snapshot through copy-back.
//! The OS releases this independent lock when the client dies.
use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::PathBuf;

use crate::{
    Context,
    error::AppError,
    pool::lease::{Heartbeat, LeaseTimes},
    runner::content_hash,
    state::Member,
    system,
};

pub struct Checkout {
    pub waited: bool,
    _lock: File,
    owner: PathBuf,
}

impl Checkout {
    pub fn acquire(
        ctx: &Context,
        member: &Member,
        label: &str,
        times: LeaseTimes,
        warm: bool,
    ) -> Result<(Self, Heartbeat), AppError> {
        let dir = ctx.paths.state_dir();
        system::private_directory()
            .create(dir)
            .map_err(|e| AppError::io("creating state directory", e))?;
        let prefix = format!("checkout-{}", content_hash(member.name.as_bytes()));
        let owner = dir.join(format!("{prefix}.owner"));
        let file = system::private_file()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(format!("{prefix}.lock")))
            .map_err(|e| AppError::io("opening member checkout lock", e))?;
        let id = member.id.as_deref().expect("connected member");
        let (waited, heartbeat) = match file.try_lock() {
            Ok(()) => {
                let first = if warm {
                    times.first_renewal(member)
                } else {
                    std::time::Duration::ZERO
                };
                (
                    false,
                    Heartbeat::for_member_after(&ctx.paths, id, times, first),
                )
            }
            Err(TryLockError::WouldBlock) => {
                let heartbeat = Heartbeat::for_member(&ctx.paths, id, times);
                let holder = std::fs::read_to_string(&owner)
                    .unwrap_or_else(|_| "another checkout command".into());
                ctx.out.note(format_args!("waiting for {holder}"));
                file.lock()
                    .map_err(|e| AppError::io("waiting for member checkout lock", e))?;
                (true, heartbeat)
            }
            Err(TryLockError::Error(e)) => return Err(AppError::io("locking member checkout", e)),
        };
        let guard = Self {
            _lock: file,
            owner,
            waited,
        };
        // This is a display label only. The lock file is never unlinked.
        let mut note = system::private_file()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&guard.owner)
            .map_err(|e| AppError::io("opening workspace owner record", e))?;
        write!(note, "{label} (pid {})", std::process::id())
            .map_err(|e| AppError::io("writing workspace owner", e))?;
        Ok((guard, heartbeat))
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.owner);
    }
}
