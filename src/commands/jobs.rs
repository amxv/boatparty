//! Detached finite jobs use an independent local run client. It owns the
//! normal checkout lock, reconnect protocol, copy-back and member heartbeat.
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::transport::ssh::shell_quote;
use crate::{
    Context, cli::RunArgs, error::AppError, project::Workspace, stream::Stream, sync::Sink, system,
};

#[derive(Deserialize, Serialize)]
struct Job {
    pid: u32,
    submitted_at: String,
    timeout_seconds: u32,
    member: Option<String>,
}

fn root(ctx: &Context, project: &str) -> PathBuf {
    ctx.paths.state_dir().join("jobs").join(project)
}

fn valid(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())
}

fn io(err: std::io::Error) -> AppError {
    AppError::io("detached job", err)
}

fn project_name(ctx: &Context) -> Result<String, AppError> {
    Ok(Workspace::current()?
        .load_project(&ctx.paths)?
        .name()
        .into())
}

pub fn submit(ctx: &Context, args: &RunArgs) -> Result<u8, AppError> {
    let ws = Workspace::current()?;
    let project = ws.load_project(&ctx.paths)?;
    let line = match args.words.split_first() {
        Some((name, rest)) => project.named_command(name, rest)?,
        None => super::run::command_line(args)
            .ok_or_else(|| AppError::new("usage", "missing command"))?,
    };
    let seconds = args
        .timeout
        .or(project.config().run.timeout_seconds)
        .map_or(3600, |n| n.get());
    let id = system::random_hex(16)?;
    let dir = root(ctx, project.name()).join(&id);
    system::private_directory().create(&dir).map_err(io)?;
    let log = system::private_file()
        .write(true)
        .create_new(true)
        .open(dir.join("output"))
        .map_err(io)?;
    let mut child = Command::new(std::env::current_exe().map_err(io)?);
    child
        .args(["job-worker", project.name(), &id, "--", &line])
        .current_dir(ws.root)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(io)?)
        .stderr(log);
    #[cfg(unix)]
    system::separate_process_group(&mut child);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut child, 0x208);
    let child = child.spawn().map_err(io)?;
    let job = Job {
        pid: child.id(),
        submitted_at: crate::runs::rfc3339(system::now_ms()),
        timeout_seconds: seconds,
        member: args.member.clone(),
    };
    // The worker cannot start running until the submission has committed.
    fs::write(
        dir.join("pending"),
        serde_json::to_vec(&job).expect("job serializes"),
    )
    .map_err(io)?;
    fs::rename(dir.join("pending"), dir.join("job")).map_err(io)?;
    if ctx.out.is_json() {
        ctx.out
            .document(&json!({"ok":true,"job":id,"timeout_seconds":seconds}));
    } else {
        ctx.out.text(id);
    }
    Ok(0)
}

pub fn worker(ctx: &Context, project: &str, id: &str, lines: &[String]) -> Result<u8, AppError> {
    if !valid(id) || project_name(ctx)? != project || lines.len() != 1 {
        return Err(AppError::new("usage", "invalid job worker invocation"));
    }
    let dir = root(ctx, project).join(id);
    let start = std::time::Instant::now();
    while !dir.join("job").exists() && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let job = load(&dir)?;
    if job.pid != std::process::id() {
        return Err(AppError::new("usage", "job belongs to another worker"));
    }
    let quoted = shell_quote(&lines[0]);
    // Wrap the whole output pipeline in the timeout's process group.
    let pipeline = format!("set -o pipefail; bash -c {quoted} 2>&1 | tee \"$jobdir/output\"");
    let line = format!(
        "export jobdir=\"$HOME/.boatparty/jobs/{id}\"; (umask 077; mkdir -p \"$jobdir\") || exit 125; timeout --kill-after=5s {}s bash -c {}; rc=$?; printf '%s\\n' \"$rc\" > \"$jobdir/exit\"; exit \"$rc\"",
        job.timeout_seconds,
        shell_quote(&pipeline)
    );
    let result = super::run::run_as(
        ctx,
        &RunArgs {
            detach: false,
            timeout: std::num::NonZeroU32::new(job.timeout_seconds),
            member: job.member,
            sh: Some(line),
            words: vec![],
            command: vec![],
        },
        None,
    );
    let code = result.as_ref().copied().unwrap_or(125);
    fs::write(dir.join("finishing"), code.to_string()).map_err(io)?;
    fs::rename(dir.join("finishing"), dir.join("exit")).map_err(io)?;
    result
}

fn load(dir: &Path) -> Result<Job, AppError> {
    let data = fs::read(dir.join("job")).map_err(io)?;
    serde_json::from_slice(&data)
        .map_err(|e| AppError::new("io", format!("invalid job record: {e}")))
}

fn progress(dir: &Path, job: &Job) -> Result<(&'static str, Option<u8>), AppError> {
    match fs::read_to_string(dir.join("exit")) {
        Ok(raw) => Ok((
            "finished",
            Some(
                raw.trim()
                    .parse()
                    .map_err(|_| AppError::new("io", "invalid job exit code"))?,
            ),
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && system::pid_alive(job.pid) => {
            Ok(("running", None))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // The process can finish between the first read and liveness check.
            if dir.join("exit").exists() {
                return progress(dir, job);
            }
            Ok(("lost", None))
        }
        Err(e) => Err(io(e)),
    }
}

pub(super) fn rows(ctx: &Context, project: &str) -> Result<Vec<Value>, AppError> {
    let dirs = match fs::read_dir(root(ctx, project)) {
        Ok(dirs) => dirs,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(io(e)),
    };
    let mut rows = vec![];
    for dir in dirs {
        let dir = dir.map_err(io)?;
        let id = dir.file_name().to_string_lossy().into_owned();
        if !valid(&id) || !dir.path().join("job").exists() {
            continue;
        }
        let job = load(&dir.path())?;
        let (state, exit_code) = progress(&dir.path(), &job)?;
        rows.push(json!({"id":id,"submitted_at":job.submitted_at,"state":state,"exit_code":exit_code,"timeout_seconds":job.timeout_seconds}));
    }
    rows.sort_by(|a, b| {
        a["submitted_at"]
            .as_str()
            .cmp(&b["submitted_at"].as_str())
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    Ok(rows)
}

pub(super) fn print(ctx: &Context, jobs: &[Value]) {
    for j in jobs {
        ctx.out.text(format_args!(
            "job {} {}{}",
            j["id"].as_str().unwrap_or_default(),
            j["state"].as_str().unwrap_or_default(),
            j["exit_code"]
                .as_u64()
                .map(|c| format!(" (exit {c})"))
                .unwrap_or_default()
        ));
    }
}
pub fn list(ctx: &Context) -> Result<u8, AppError> {
    let project = project_name(ctx)?;
    let jobs = rows(ctx, &project)?;
    if ctx.out.is_json() {
        ctx.out
            .document(&json!({"ok":true,"project":project,"jobs":jobs}));
    } else {
        print(ctx, &jobs);
    }
    Ok(0)
}

pub fn read(ctx: &Context, id: &str, follow: bool, wait: bool) -> Result<u8, AppError> {
    let project = project_name(ctx)?;
    let dir = root(ctx, &project).join(id);
    if !valid(id) || !dir.join("job").exists() {
        return Err(AppError::new("no_job", format!("no such job in {project}")));
    }
    let job = load(&dir)?;
    let mut stream = Stream::new(ctx.out.is_json());
    let mut file = File::open(dir.join("output")).map_err(io)?;
    loop {
        let (state, code) = progress(&dir, &job)?;
        if !wait || state != "running" {
            if wait {
                let offset = file.metadata().map_err(io)?.len().saturating_sub(65536);
                file.seek(SeekFrom::Start(offset)).map_err(io)?;
            }
            let mut buf = [0u8; 8192];
            loop {
                let n = file.read(&mut buf).map_err(io)?;
                if n == 0 {
                    break;
                }
                stream.stdout(&buf[..n]);
            }
        }
        if !follow || state != "running" {
            if wait && state == "lost" {
                return Err(AppError::new(
                    "run_failed",
                    "detached job worker exited without a result",
                ));
            }
            stream.result(json!({"ok":true,"job":id,"state":state,"exit_code":code}));
            return Ok(if wait { code.unwrap_or(125) } else { 0 });
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
