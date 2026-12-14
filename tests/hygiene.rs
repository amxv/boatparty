//! Restore hygiene on the runner: setup steps wait for a restore to finish,
//! files a restore left to root go back to the user, an inconsistent apt
//! state is named and repaired once per boot, a command's TMPDIR stays
//! while a process it left running uses it, an ensure step's run must leave
//! its check passing, and the Node.js presets' repairs repair.

#![cfg(unix)] // These fixtures execute the Linux runner or POSIX tool shims locally.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::TempDir;
use common::member::{Member, record, step_log};
use common::runner::write;

/// An executable `name` in `<member root>/bin`, first on the runner's PATH.
fn tool(member: &Member, name: &str, script: &str) -> PathBuf {
    let bin = member.root().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let path = bin.join(name);
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    member.set_env(
        "PATH",
        &format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );
    path
}

/// Wait until `check` holds or `limit` passes.
fn eventually(limit: Duration, check: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    check()
}

fn lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn id(flag: &str) -> String {
    let output = std::process::Command::new("id").arg(flag).output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

#[test]
fn setup_steps_wait_while_the_sandbox_restores_or_its_package_database_reads_empty() {
    let root = TempDir::new("setup-wait-log");
    let mut member = Member::new(
        "setup-wait",
        &format!(
            "[[setup]]\nname = \"system\"\nrun = \"{}\"\n",
            record(root.path(), "system")
        ),
    );
    // Still restoring: the command runs, its setup waits.
    member.set_env("BOATPARTY_RUNNER_HYDRATING", "1");
    let run = member.run("echo ran");
    assert_eq!(run.exit(), 0, "{}", run.stderr);
    assert_eq!(run.stdout, "ran\n");
    assert!(
        run.stderr
            .contains("boatparty: note: setup steps wait for the next command"),
        "{}",
        run.stderr
    );
    assert!(step_log(root.path()).is_empty());

    // Restored, but dpkg reads an empty package database, as it did on a
    // machine still restoring its system files.
    member.set_env("BOATPARTY_RUNNER_HYDRATING", "0");
    let dpkg = tool(&member, "dpkg-query", "#!/bin/sh\nexit 1\n");
    let run = member.run("true");
    assert_eq!(run.exit(), 0, "{}", run.stderr);
    assert!(run.stderr.contains("setup steps wait"), "{}", run.stderr);
    assert!(step_log(root.path()).is_empty());

    fs::write(&dpkg, "#!/bin/sh\nprintf 'install ok installed'\n").unwrap();
    let run = member.run("true");
    assert_eq!(run.exit(), 0, "{}", run.stderr);
    assert!(
        run.stderr
            .contains("boatparty: setup system (the sandbox started)"),
        "{}",
        run.stderr
    );
    assert_eq!(step_log(root.path()), ["system"]);
}

#[test]
fn files_root_owns_go_back_to_the_user_once_per_boot_after_the_restore() {
    let mut member = Member::new("owned", "");
    let calls = member.root().join("sudo.log");
    tool(
        &member,
        "sudo",
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
            calls.display()
        ),
    );
    // Still restoring: nothing walks the half-restored home.
    member.set_env("BOATPARTY_RUNNER_HYDRATING", "1");
    assert_eq!(member.run("true").exit(), 0);
    std::thread::sleep(Duration::from_millis(500));
    assert!(lines(&calls).is_empty(), "{:?}", lines(&calls));

    member.set_env("BOATPARTY_RUNNER_HYDRATING", "0");
    assert_eq!(member.run("true").exit(), 0);
    assert!(
        eventually(Duration::from_secs(10), || lines(&calls).len() == 1),
        "{:?}",
        lines(&calls)
    );
    // The home stands in for the user's; the checkout is inside it.
    let home = member.remote().parent().unwrap();
    assert_eq!(
        lines(&calls)[0],
        format!(
            "-n find {} -xdev -user root -exec chown -h {}:{} {{}} +",
            home.display(),
            id("-u"),
            id("-g")
        )
    );
    // Once per boot.
    assert_eq!(member.run("true").exit(), 0);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(lines(&calls).len(), 1);
    member.set_env("BOATPARTY_RUNNER_BOOT_ID", "restored");
    assert_eq!(member.run("true").exit(), 0);
    assert!(
        eventually(Duration::from_secs(10), || lines(&calls).len() == 2),
        "{:?}",
        lines(&calls)
    );
}

/// A daemon the command started keeps its TMPDIR, and the first command
/// after it ends removes the folder. Linux only: other processes'
/// environments are read from /proc.
#[test]
#[cfg(target_os = "linux")]
fn a_daemon_the_command_left_running_keeps_its_tmpdir_until_it_ends() {
    let mut member = Member::new("tmp-kept", "");
    let shm = member.root().join("shm");
    let pid_file = member.root().join("daemon.pid");
    let run = member.run(&format!(
        "echo \"$TMPDIR\"; perl -MPOSIX -e 'POSIX::setsid(); exec \"sleep\", 60' </dev/null >/dev/null 2>&1 & echo $! > '{}'",
        pid_file.display()
    ));
    assert_eq!(run.exit(), 0, "{}", run.stderr);
    let tmp = PathBuf::from(run.stdout.trim());
    assert!(tmp.is_dir(), "the daemon's TMPDIR was removed under it");

    // Another command keeps it too, and removes only its own.
    let other = member.run("echo \"$TMPDIR\"");
    assert_eq!(other.exit(), 0, "{}", other.stderr);
    assert_ne!(other.stdout.trim(), tmp.to_str().unwrap());
    assert!(tmp.is_dir());
    assert!(!Path::new(other.stdout.trim()).exists());

    let daemon = fs::read_to_string(&pid_file).unwrap().trim().to_string();
    std::process::Command::new("kill")
        .arg(&daemon)
        .status()
        .unwrap();
    let alive = || Path::new(&format!("/proc/{daemon}")).exists();
    assert!(eventually(Duration::from_secs(10), || !alive()));
    assert_eq!(member.run("true").exit(), 0);
    assert!(!tmp.exists(), "nothing uses it any more");
    assert_eq!(fs::read_dir(&shm).unwrap().count(), 0);
}

#[test]
fn an_ensure_run_that_leaves_its_check_failing_is_repaired_once_then_fails_the_step() {
    let root = TempDir::new("recheck-log");
    let log = root.path().join("runs.log");
    let mut member = Member::new(
        "recheck",
        &format!(
            "[[ensure]]\nname = \"deps\"\nkey_files = [\"deps.lock\"]\n\
             check = '''test -f whole || {{ echo deps are broken >&2; exit 1; }}'''\n\
             run = '''echo \"repair=$BOATPARTY_ENSURE_REPAIR\" >> '{}'; \
             if [ \"$BOATPARTY_ENSURE_REPAIR\" = 1 ] && [ ! -f never ]; then touch whole; fi'''\n",
            log.display()
        ),
    );
    write(&member.local.join("deps.lock"), "v1\n");
    write(&member.local.join(".gitignore"), "ignored/\nwhole\nnever\n");

    // The first run (no repair) leaves the check failing; the repair fixes it.
    let first = member.run("echo ran");
    assert_eq!(first.exit(), 0, "{}", first.stderr);
    assert_eq!(first.stdout, "ran\n");
    assert_eq!(lines(&log), ["repair=0", "repair=1"]);
    assert!(
        first
            .stderr
            .contains("boatparty: ensure deps (its check failed after the run)"),
        "{}",
        first.stderr
    );

    // A failed check runs the step as a repair straight away.
    fs::remove_file(member.remote().join("whole")).unwrap();
    let second = member.run("true");
    assert_eq!(second.exit(), 0, "{}", second.stderr);
    assert_eq!(lines(&log), ["repair=0", "repair=1", "repair=1"]);

    // A repair that changes nothing fails the step, with the check's output.
    fs::remove_file(member.remote().join("whole")).unwrap();
    write(&member.remote().join("never"), "");
    let third = member.run("echo ran");
    assert_eq!(third.exit(), 1, "{}", third.stderr);
    assert!(third.stdout.is_empty(), "the command must not run");
    assert_eq!(third.events, ["preparing", "failed-step ensure.deps"]);
    assert!(third.stderr.contains("deps are broken"), "{}", third.stderr);
    assert!(
        third.stderr.contains(
            "boatparty: ensure step deps ran, but its check still fails; the command did not run"
        ),
        "{}",
        third.stderr
    );
}

/// Stand-ins for dpkg, dpkg-query, apt-get and sudo, driven by files in
/// `dir`: `broken` makes `apt-get check` report dbus-x11's unmet
/// dependencies, `half` makes `dpkg --audit` list a package dpkg left
/// unconfigured, `stuck` makes `apt-get -f install` change nothing and
/// `nosudo` takes passwordless sudo away. Every apt and dpkg call is logged.
fn fake_packages(member: &Member, dir: &Path) -> PathBuf {
    let log = dir.join("apt.log");
    let d = dir.display();
    let l = log.display();
    tool(
        member,
        "dpkg-query",
        "#!/bin/sh\nprintf 'install ok installed'\n",
    );
    tool(
        member,
        "dpkg",
        &format!(
            "#!/bin/sh\necho \"dpkg $*\" >> '{l}'\n\
             case \"$1\" in\n\
             --audit) if [ -f '{d}/half' ]; then\n\
               echo 'The following packages are only half configured, probably due to problems'\n\
               echo 'configuring them the first time.'\n\
               echo ' libfoo               a library'\n\
             fi ;;\n\
             --configure) rm -f '{d}/half' ;;\n\
             esac\n"
        ),
    );
    tool(
        member,
        "apt-get",
        &format!(
            "#!/bin/sh\necho \"apt-get $* frontend=${{DEBIAN_FRONTEND:-}}\" >> '{l}'\n\
             case \"$*\" in\n\
             check*) if [ -f '{d}/broken' ]; then\n\
               echo 'The following packages have unmet dependencies:'\n\
               echo ' dbus-x11 : Depends: dbus-bin (= 1.14.10-4ubuntu4.1) but 1.14.10-4ubuntu4.2 is installed'\n\
               echo '            Depends: libdbus-1-3 (= 1.14.10-4ubuntu4.1) but 1.14.10-4ubuntu4.2 is installed'\n\
               echo \"E: Unmet dependencies. Try 'apt --fix-broken install' with no packages (or specify a solution).\"\n\
               exit 100\n\
             fi ;;\n\
             *-f\\ install*) [ -f '{d}/stuck' ] || rm -f '{d}/broken' ;;\n\
             install*) if [ -f '{d}/broken' ]; then echo 'E: Unmet dependencies.' >&2; exit 100; fi ;;\n\
             esac\n"
        ),
    );
    tool(
        member,
        "sudo",
        &format!(
            "#!/bin/sh\n[ \"$1\" = -n ] && shift\n\
             if [ -f '{d}/nosudo' ]; then echo 'sudo: a password is required' >&2; exit 1; fi\n\
             case \"$1\" in find) exit 0 ;; esac\nexec \"$@\"\n"
        ),
    );
    log
}

#[test]
fn an_inconsistent_apt_state_is_named_and_repaired_once_per_boot() {
    let scratch = TempDir::new("apt-state");
    let dir = scratch.path();
    let mut member = Member::new(
        "apt",
        "[[ensure]]\nname = \"libfoo\"\ncheck = \"test -f installed\"\n\
         run = \"apt-get install -y libfoo && touch installed\"\n",
    );
    write(&member.local.join(".gitignore"), "ignored/\ninstalled\n");
    let log = fake_packages(&member, dir);
    member.set_env("BOATPARTY_RUNNER_PACKAGES", "1");
    let calls = || lines(&log);
    let checks = || {
        calls()
            .iter()
            .filter(|c| c.starts_with("apt-get check") || c.starts_with("dpkg --audit"))
            .count()
    };
    let repairs = || {
        calls()
            .into_iter()
            .filter(|c| !c.starts_with("apt-get check") && !c.starts_with("dpkg --audit"))
            .collect::<Vec<_>>()
    };
    write(&dir.join("broken"), "");

    // Still restoring: nothing is checked, and an install fails as it did
    // before the check existed.
    member.set_env("BOATPARTY_RUNNER_HYDRATING", "1");
    let run = member.run("echo ran");
    assert_eq!(run.exit(), 100, "{}", run.stderr);
    assert_eq!(checks(), 0, "{:?}", calls());
    assert!(!run.stderr.contains("apt state"), "{}", run.stderr);
    fs::remove_file(&log).unwrap();

    // Restored: the state is named, repaired the way apt suggests, and the
    // ensure step that installs a package runs on a working apt.
    member.set_env("BOATPARTY_RUNNER_HYDRATING", "0");
    let run = member.run("echo ran");
    assert_eq!(run.exit(), 0, "{}", run.stderr);
    assert_eq!(run.stdout, "ran\n");
    for line in [
        "boatparty: apt state inconsistent after the machine started: dbus-x11\n\
         boatparty:   dbus-x11 : Depends: dbus-bin (= 1.14.10-4ubuntu4.1) but 1.14.10-4ubuntu4.2 is installed\n",
        "boatparty:   E: Unmet dependencies.",
        "boatparty: repairing it with apt-get -f install --no-remove\n",
        "boatparty: repaired the apt state in ",
        "s: dbus-x11\n",
    ] {
        assert!(run.stderr.contains(line), "{line}: {}", run.stderr);
    }
    assert_eq!(run.events[0], "apt-repaired dbus-x11");
    assert!(run.events.contains(&"preparing".to_string()));
    let done = repairs();
    assert_eq!(done.len(), 2, "{done:?}");
    assert_eq!(
        done[0],
        "apt-get -f install -y -q --no-remove -o DPkg::Lock::Timeout=120 \
         -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold \
         frontend=noninteractive"
    );
    assert!(done[1].starts_with("apt-get install -y libfoo"), "{done:?}");

    // Once per boot: the next command asks apt nothing.
    let before = calls().len();
    let run = member.run("true");
    assert_eq!(run.exit(), 0, "{}", run.stderr);
    assert_eq!(calls().len(), before);
    assert!(!run.stderr.contains("apt state"), "{}", run.stderr);

    // A new boot whose state the repair cannot fix: apt's package lists are
    // refreshed and the repair tried once more, then the state is reported
    // as still broken, and the failing step names it as the likely cause.
    member.set_env("BOATPARTY_RUNNER_BOOT_ID", "second-boot");
    write(&dir.join("broken"), "");
    write(&dir.join("stuck"), "");
    fs::remove_file(member.remote().join("installed")).unwrap();
    fs::remove_file(&log).unwrap();
    let run = member.run("echo ran");
    assert_eq!(run.exit(), 100, "{}", run.stderr);
    assert!(run.stdout.is_empty(), "the command must not run");
    assert_eq!(
        run.events,
        [
            "apt-inconsistent dbus-x11",
            "preparing",
            "failed-step ensure.libfoo"
        ]
    );
    assert_eq!(
        repairs()
            .iter()
            .map(|c| c.split(' ').take(3).collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>(),
        [
            "apt-get -f install",
            "apt-get update -q",
            "apt-get -f install",
            "apt-get install -y"
        ]
    );
    for line in [
        "boatparty: apt state still inconsistent after the repair: dbus-x11; apt installs fail until it is repaired",
        "boatparty: ensure step libfoo failed (exit 100); the command did not run\n\
         boatparty: note: the apt state is inconsistent (dbus-x11), which makes apt installs fail\n",
    ] {
        assert!(run.stderr.contains(line), "{line}: {}", run.stderr);
    }

    // Reported again before every command of that boot, never repaired twice.
    fs::remove_file(&log).unwrap();
    let run = member.run("true");
    assert!(
        run.stderr.contains(
            "boatparty: apt state still inconsistent: dbus-x11 (sudo apt-get -f install repairs it;"
        ),
        "{}",
        run.stderr
    );
    assert_eq!(run.events[0], "apt-inconsistent dbus-x11");
    assert!(
        repairs().iter().all(|c| !c.contains("-f install")),
        "{:?}",
        repairs()
    );

    // Repaired by hand: quiet again.
    fs::remove_file(dir.join("broken")).unwrap();
    let run = member.run("echo ran");
    assert_eq!(run.exit(), 0, "{}", run.stderr);
    assert!(!run.stderr.contains("apt state"), "{}", run.stderr);

    // Packages dpkg left unconfigured are configured, and nothing else runs.
    member.set_env("BOATPARTY_RUNNER_BOOT_ID", "third-boot");
    fs::remove_file(dir.join("stuck")).unwrap();
    write(&dir.join("half"), "");
    fs::remove_file(&log).unwrap();
    let run = member.run("true");
    assert_eq!(run.exit(), 0, "{}", run.stderr);
    assert!(
        run.stderr
            .contains("boatparty: apt state inconsistent after the machine started: libfoo\n"),
        "{}",
        run.stderr
    );
    assert_eq!(run.events[0], "apt-repaired libfoo");
    assert_eq!(
        repairs(),
        ["dpkg --configure -a --force-confdef --force-confold"]
    );

    // Without passwordless sudo it is only reported. (As root the runner
    // needs no sudo.)
    if id("-u") != "0" {
        member.set_env("BOATPARTY_RUNNER_BOOT_ID", "fourth-boot");
        write(&dir.join("broken"), "");
        write(&dir.join("nosudo"), "");
        let run = member.run("true");
        assert!(
            run.stderr
                .contains("boatparty: repairing it needs root: run sudo apt-get -f install\n"),
            "{}",
            run.stderr
        );
        assert_eq!(run.events[0], "apt-inconsistent dbus-x11");
    }
}

/// A stand-in for Bun that installs like Bun does: each dependency of
/// package.json goes into the isolated store with a `bin` and a top-level
/// link, but only when its directory is missing, and nothing is removed.
const FAKE_BUN: &str = r#"#!/usr/bin/env perl
use strict;
use JSON::PP;
if (($ARGV[0] // "") eq "--version") { print "1.3.0\n"; exit 0 }
exit 0 unless ($ARGV[0] // "") eq "install";
open(my $file, "<", "package.json") or die;
my $manifest = decode_json(do { local $/; <$file> });
mkdir "node_modules";
mkdir "node_modules/.bun";
for my $name (keys %{ $manifest->{dependencies} || {} }) {
    my $store = "node_modules/.bun/$name\@1.0.0";
    my $package = "$store/node_modules/$name";
    next if -d $package;
    system("mkdir", "-p", $package) == 0 or die;
    open(my $out, ">", "$package/package.json") or die;
    print $out encode_json({ name => $name, bin => { $name => "cli.js" } });
    close $out;
    open($out, ">", "$package/cli.js") or die;
    close $out;
    symlink(".bun/$name\@1.0.0/node_modules/$name", "node_modules/$name") unless -l "node_modules/$name";
}
"#;

#[test]
fn the_bun_preset_repairs_what_bun_install_leaves_alone() {
    let mut member = Member::new("bun-repair", "presets = [\"bun\"]\n");
    let bun = tool(&member, "bun", FAKE_BUN);
    write(
        &member.local.join("package.json"),
        "{\"dependencies\": {\"tool\": \"1.0.0\", \"old\": \"1.0.0\"}}\n",
    );
    write(&member.local.join("bun.lock"), "v1\n");
    write(
        &member.local.join(".gitignore"),
        "ignored/\nnode_modules/\n",
    );
    let first = member.run("true");
    assert_eq!(first.exit(), 0, "{}", first.stderr);
    let modules = member.remote().join("node_modules");
    let cli = modules.join(".bun/tool@1.0.0/node_modules/tool/cli.js");
    assert!(cli.exists());

    // A restore loses a bin target. Bun's own install sees the package's
    // directory and changes nothing.
    fs::remove_file(&cli).unwrap();
    let status = std::process::Command::new(&bun)
        .arg("install")
        .current_dir(member.remote())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!cli.exists(), "the stand-in installs like Bun");
    let repaired = member.run("true");
    assert_eq!(repaired.exit(), 0, "{}", repaired.stderr);
    assert!(
        repaired
            .stderr
            .contains("boatparty: ensure bun-install (its check failed)"),
        "{}",
        repaired.stderr
    );
    assert!(cli.exists(), "the repair put the bin target back");

    // package.json drops a dependency: Bun keeps its link, the repair after
    // the install removes it.
    write(
        &member.local.join("package.json"),
        "{\"dependencies\": {\"tool\": \"1.0.0\"}}\n",
    );
    write(&member.local.join("bun.lock"), "v2\n");
    let dropped = member.run("true");
    assert_eq!(dropped.exit(), 0, "{}", dropped.stderr);
    assert!(
        dropped
            .stderr
            .contains("boatparty: ensure bun-install (its check failed after the run)"),
        "{}",
        dropped.stderr
    );
    assert!(fs::symlink_metadata(modules.join("old")).is_err());
    assert!(modules.join("tool/cli.js").exists());
    // Whole now: nothing runs.
    let settled = member.run("true");
    assert!(
        !settled.stderr.contains("bun-install"),
        "{}",
        settled.stderr
    );
}

#[test]
fn the_bun_check_names_lost_files_missing_dependencies_and_stale_links() {
    let project = boatparty::project::ProjectConfig::parse(
        "version=1\n[project]\nname='app'\npresets=['bun']",
        Path::new("boatparty.toml"),
    )
    .unwrap();
    let check = project
        .config()
        .ensure
        .iter()
        .find(|s| s.name == "bun-install")
        .unwrap()
        .check
        .clone()
        .unwrap();
    let root = TempDir::new("bun-check");
    let dir = root.path();
    write(
        &dir.join("package.json"),
        "{\"dependencies\": {\"@scope/pkg\": \"1\"}, \"devDependencies\": {\"tool\": \"1\"}}",
    );
    let store = |entry: &str, name: &str| {
        dir.join(format!("node_modules/.bun/{entry}/node_modules/{name}"))
    };
    write(
        &store("@scope+pkg@1.2.3+hash", "@scope/pkg").join("package.json"),
        "{}",
    );
    write(
        &store("tool@1.0.0", "tool").join("package.json"),
        "{\"bin\": {\"tool\": \"bin/tool.js\"}}",
    );
    write(&store("tool@1.0.0", "tool").join("bin/tool.js"), "");
    write(&store("old@1.0.0", "old").join("package.json"), "{}");
    fs::create_dir_all(dir.join("node_modules/@scope")).unwrap();
    let link = |target: &str, path: &str| {
        std::os::unix::fs::symlink(target, dir.join("node_modules").join(path)).unwrap()
    };
    link(
        "../.bun/@scope+pkg@1.2.3+hash/node_modules/@scope/pkg",
        "@scope/pkg",
    );
    link(".bun/tool@1.0.0/node_modules/tool", "tool");
    let problems = || {
        let output = std::process::Command::new("bash")
            .current_dir(dir)
            .args(["-c", &check])
            .output()
            .unwrap();
        let text = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.success(), text.is_empty(), "{text}");
        text
    };
    assert_eq!(problems(), "");

    link(".bun/old@1.0.0/node_modules/old", "old");
    assert_eq!(
        problems(),
        "node_modules: old is no longer in package.json\n"
    );
    fs::remove_file(dir.join("node_modules/old")).unwrap();

    fs::remove_file(store("tool@1.0.0", "tool").join("bin/tool.js")).unwrap();
    assert_eq!(problems(), "node_modules: tool lost bin/tool.js\n");
    write(&store("tool@1.0.0", "tool").join("bin/tool.js"), "");

    fs::remove_file(store("@scope+pkg@1.2.3+hash", "@scope/pkg").join("package.json")).unwrap();
    assert_eq!(problems(), "node_modules: @scope/pkg has no package.json\n");
    write(
        &store("@scope+pkg@1.2.3+hash", "@scope/pkg").join("package.json"),
        "{}",
    );

    fs::remove_file(dir.join("node_modules/tool")).unwrap();
    assert_eq!(problems(), "node_modules: tool is not installed\n");

    // The hoisted layout: a package directory bun.lock no longer lists.
    let hoisted = TempDir::new("bun-hoisted");
    let dir = hoisted.path();
    write(
        &dir.join("package.json"),
        "{\"dependencies\": {\"is-number\": \"7.0.0\"}}",
    );
    write(
        &dir.join("bun.lock"),
        "{\n  \"packages\": {\n    \"is-number\": [\"is-number@7.0.0\", \"\", {}, \"sha\"],\n  },\n}\n",
    );
    write(&dir.join("node_modules/is-number/package.json"), "{}");
    let run_check = || {
        let output = std::process::Command::new("bash")
            .current_dir(dir)
            .args(["-c", &check])
            .output()
            .unwrap();
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run_check(), "");
    write(&dir.join("node_modules/left-pad/package.json"), "{}");
    assert_eq!(
        run_check(),
        "node_modules: left-pad is no longer in bun.lock\n"
    );
}
