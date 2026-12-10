//! A scratch member for tests of the project's settings on the runner: the
//! runner run locally with a project's RunnerSpec against scratch
//! repositories.

use std::fs;
use std::path::Path;

use boatparty::project::ProjectConfig;
use boatparty::runner::RunnerSpec;
use boatparty::sync::{self, History, MirrorRequest, RunEnd, RunOutcome, Sink, WorktreeInfo};

use super::TempDir;
use super::runner::{LocalRunner, base_repo};

#[derive(Default)]
pub struct Collect {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub events: Vec<String>,
}

impl Sink for Collect {
    fn stdout(&mut self, bytes: &[u8]) {
        self.stdout.extend_from_slice(bytes);
    }

    fn stderr(&mut self, bytes: &[u8]) {
        self.stderr.extend_from_slice(bytes);
    }

    fn event(&mut self, name: &str) {
        self.events.push(name.to_string());
    }
}

pub struct Run {
    pub outcome: RunOutcome,
    pub stdout: String,
    pub stderr: String,
    pub events: Vec<String>,
}

impl Run {
    pub fn exit(&self) -> i32 {
        match self.outcome.end {
            RunEnd::Done { exit_code, .. } => exit_code,
            ref other => panic!("no result: {other:?}; stderr {}", self.stderr),
        }
    }
}

/// A scratch member: the runner run locally with the spec of `config`
/// (the body of a boatparty.toml after `[project]`).
pub struct Member {
    _root: TempDir,
    pub local: std::path::PathBuf,
    pub host: LocalRunner,
    pub known: Vec<String>,
}

impl Member {
    pub fn new(label: &str, config: &str) -> Self {
        let root = TempDir::new(label);
        let local = base_repo(root.path());
        let host = LocalRunner::new(root.path(), "remote");
        let text = format!("version = 1\n[project]\nname = \"app\"\n{config}");
        let project = ProjectConfig::parse(&text, Path::new("boatparty.toml")).unwrap();
        *host.spec.borrow_mut() = Some(RunnerSpec::new(project.config()));
        let shm = root.path().join("shm");
        fs::create_dir_all(&shm).unwrap();
        host.env
            .borrow_mut()
            .push(("BOATPARTY_RUNNER_SHM".into(), shm.display().to_string()));
        Self {
            _root: root,
            local,
            host,
            known: Vec::new(),
        }
    }

    pub fn root(&self) -> &Path {
        self.local.parent().unwrap()
    }

    pub fn remote(&self) -> &Path {
        &self.host.repo
    }

    pub fn set_env(&self, name: &str, value: &str) {
        let mut env = self.host.env.borrow_mut();
        env.retain(|(key, _)| key != name);
        env.push((name.into(), value.into()));
    }

    fn request<'a>(
        &'a self,
        info: &'a WorktreeInfo,
        snapshot: &'a sync::Snapshot,
        refs: &'a [sync::LocalRef],
    ) -> MirrorRequest<'a> {
        MirrorRequest {
            project: "app",
            info,
            snapshot,
            refs,
            send_refs: true,
            known: &self.known,
            history: History::Full,
            seed: None,
        }
    }

    pub fn run(&mut self, command: &str) -> Run {
        let info = WorktreeInfo::read(&self.local).unwrap();
        let snapshot = sync::snapshot(&info).unwrap();
        let refs = sync::local_refs(&info).unwrap();
        let request = self.request(&info, &snapshot, &refs);
        let mut printed = Collect::default();
        let outcome = sync::run_command(
            &self.host,
            &request,
            command,
            &mut printed,
            &sync::NeverCancel,
        )
        .unwrap();
        if !outcome.known.is_empty() {
            self.known = outcome.known.clone();
        }
        Run {
            outcome,
            stdout: String::from_utf8_lossy(&printed.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&printed.stderr).into_owned(),
            events: printed.events,
        }
    }

    pub fn load(&mut self) -> String {
        let info = WorktreeInfo::read(&self.local).unwrap();
        let snapshot = sync::snapshot(&info).unwrap();
        let refs = sync::local_refs(&info).unwrap();
        let request = self.request(&info, &snapshot, &refs);
        let mut log = Vec::new();
        let outcome = sync::mirror(&self.host, &request, &mut log).unwrap();
        self.known = outcome.known;
        String::from_utf8(log).unwrap()
    }
}

/// Lines steps appended to `<dir>/steps.log`.
pub fn step_log(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("steps.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// A step line that records that it ran.
pub fn record(member_root: &Path, name: &str) -> String {
    format!(
        "echo {name} >> '{}'",
        member_root.join("steps.log").display()
    )
}
