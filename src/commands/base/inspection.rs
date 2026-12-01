use crate::{
    Context,
    commands::{WorkspaceContext, shell},
    error::AppError,
    pool::{
        self,
        lease::{self, Heartbeat, LeaseTimes},
    },
    stream::Stream,
    transport::ssh::{SshTarget, shell_quote},
};

pub(super) fn shell(ctx: &Context, command: &[String]) -> Result<u8, AppError> {
    if ctx.out.is_json() && command.is_empty() {
        return Err(AppError::new(
            "usage",
            "base shell --json needs a command after --",
        ));
    }
    let wctx = WorkspaceContext::open(ctx)?;
    let pool = wctx.pool(ctx);
    let _guard = super::lock_base(ctx, &pool.project)?;
    let up = pool::bring_up_builder(&pool, wctx.bring_up_options(true))?;
    let id = &up.sandbox.id;
    let heartbeat =
        Heartbeat::for_member(&ctx.paths, id, LeaseTimes::from_settings(&wctx.settings));
    let result = (|| {
        super::build::verify_builder(&pool, &up.member, &up.sandbox)?;
        let line = shell::remote_command(&wctx.project.remote_checkout(), command);
        let mut stream = Stream::new(ctx.out.is_json());
        let watch = crate::commands::stop_watch::StopWatch::default();
        watch.arm(&ctx.paths, id);
        let code = if ctx.out.is_json() {
            shell::exec_framed(&up.target, &line, &mut stream, &watch)?
        } else {
            shell::exec(&up.target, &line, command.is_empty(), &watch)?
        };
        if code == 255
            && let Some(error) = crate::commands::stopped_under_command(ctx, &up.member)
        {
            return Err(error);
        }
        stream.result(serde_json::json!({"ok":true,"kind":"base shell","member":up.member.name,"exit_code":code}));
        Ok(code)
    })();
    drop(heartbeat);
    pool::release_builder(&pool);
    lease::spawn_idle_helper(&pool.project, id)?;
    result
}

/// Fail closed on an unreadable parent or an unreadable path. A dangling
/// symlink is itself a snapshot entry, so inspect it with lstat.
pub(super) fn check_paths(
    target: &SshTarget,
    checkout: &str,
    paths: &[String],
) -> Result<(), AppError> {
    if paths.is_empty() {
        return Ok(());
    }
    let script = r#"use Errno qw(ENOENT ENOTDIR);
for my $path (@ARGV) {
    $path =~ s!^~/!$ENV{HOME}/!;
    if (lstat($path)) {die "forbidden base path exists: $path\n";}
    die "cannot inspect forbidden path $path: $!\n" unless $! == ENOENT || $! == ENOTDIR;
}"#;
    let args = paths
        .iter()
        .map(|path| shell_quote(path))
        .collect::<Vec<_>>()
        .join(" ");
    let (code, message) = target.run_quiet(&format!(
        "cd {} && perl -e {} -- {args}",
        shell_quote(checkout),
        shell_quote(script)
    ))?;
    if code != 0 {
        return Err(AppError::new(
            "base_build_failed",
            format!("base path check failed: {message}"),
        ));
    }
    Ok(())
}
