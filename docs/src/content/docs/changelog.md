---
title: Changelog
description: Release notes for every boatparty version, newest first, describing user-visible changes and upgrade notes.
order: 99
category: Project
summary: User-facing release history.
---

<!-- Keep the newest release first. Describe user-visible behavior and important installation or compatibility changes rather than copying raw commit subjects. -->

Every boatparty release, newest first, with what changed for users and anything to do when upgrading. To upgrade, run the installer again (see [Installation](/docs/installation#upgrading)).

## Unreleased

- A sandbox whose package database contradicts itself after a restore is now caught and repaired before the first command of each boot, instead of surfacing as a failure of the first step that installs a package. Resumes onto a new machine have come back with some packages listed at a newer version than a package that depends on them exactly, which broke every `apt` install. The runner runs `dpkg --audit` and `apt-get check` once per boot (about 0.5 s; later commands only read a marker), names the packages, and repairs them with `dpkg --configure -a` and `apt-get -f install --no-remove`, which never removes a package. `--json` runs carry an `apt-repaired` or `apt-inconsistent` event naming them, and a step that fails while the state is still broken says so. A `[[setup]]` step that ran `apt-get -f install` as a workaround can go.
- Intel Macs are no longer supported: boatparty needs a Mac with Apple silicon. On an Intel Mac an installed copy keeps working, and the installer leaves it as it is.

## 0.8.0 - 2026-12-11

- A command that starts close to its sandbox's auto-stop no longer runs into boat's idle stop. boatparty records every auto-stop deadline it sets; within 90 seconds of it (or half the idle length, when shorter), or past it, a command first moves the deadline and checks that the sandbox still runs, resuming it if boat already stopped it. Every other command keeps the warm path, with no call to boat before it starts.
- `runs.jsonl`, `run --json` and `start --json` record how each start went: `resumed`, `reclaimed` (the resume took back the machine boat kept after the stop), `stopped_seconds` and `restore_entries`. `log` marks kept-machine and new-machine starts and ends with a summary of the last 7 days' starts, also in `log --json` as `starts`.
- A stop that does not finish because boat keeps failing to save the disk no longer goes unnoticed. `base build` forces its builder's stop after 10 minutes (or once boat gives up), fails with `stop_timeout`, and the next build replaces that builder with a new one, which starts cold; the old builder is deleted once the new base is saved. A pool or gate member is never forced by boatparty itself: a command that needs it resumes it, which keeps its writes, and fails with `stop_timeout` when boat refuses, naming `boatparty stop --force NAME`. `status` and `pool` report a member stopping for 15 minutes as stuck, with the writes at risk and that command. `stop --force` is new: it stops a sandbox even when its disk cannot be saved, keeping only its last completed snapshot. `status --json` reports `stop`, `stopping_since` and `stuck_stop` for each member (`pool --json` the last two), and `stop --json` reports `forced`; `base status` reports a builder due for replacement and replaced builders not yet deleted.
- Every command now waits until a resumed or adopted sandbox has fully restored its files before it starts work, and prints the same `restoring: N of M entries` progress as `pool warm`, then `restored its files in Ns`. Before, only `run` and `pool warm` waited: `shell`, `pipe`, `sync`, `fetch`, `forward`, `expose`, `desktop`, `service`, `start` and base builds ran on a half-restored disk, and `serve` started anyway after 30 minutes. A restore for which boat reports no progress is no longer declared stuck after 10 minutes; the 30-minute limit still applies.
- The `bun` preset's repair now repairs. `bun install` keeps a package whose directory exists even when it lost its `package.json` or a `bin` file, and never removes what an earlier install left for a dependency that was dropped, so the reinstall after a failed check changed nothing. The check now also covers `bin` files, declared dependencies and those leftovers (links `package.json` no longer names, package directories `bun.lock` no longer lists), and a repair installs into an empty `node_modules` from Bun's cache. The `pnpm` preset, whose install also leaves a damaged `node_modules` alone, repairs the same way.
- An ensure step's `check` must now pass after the step runs. A run that leaves it failing runs once more as a repair (with `BOATPARTY_ENSURE_REPAIR=1`), and if the check still fails, the step fails with the check's output instead of the command running on a broken install. A custom step whose check never passes after its run now fails; fix the check or the run.
- Setup steps no longer run on a sandbox that is still restoring its files, or whose package database does not read whole; they wait for the next command. An install on such a disk can rewrite the package database with only what it installed.
- After a restore, the first `run`, `serve` or `gate` of each boot gives back to the sandbox user every file under its home directory that root owns, in the background, so builds can change and clean up their own files again.
- Cancelling a command (Ctrl-C, `kill`, or the ten-minute cutoff for a vanished client) now stops its whole session, including process groups of their own it started, not only its process group. Step timeouts do the same. A daemon that left the session with `setsid` keeps running.
- A command's RAM `TMPDIR` now stays while a process the command left running still uses it, and is removed by a later command once nothing does. Before, a daemon a command started lost its `TMPDIR` when the command ended.

## 0.7.5 - 2026-12-01

- 0.7.4 was tagged but never published because a new test needed `timeout`, which macOS lacks. Its changes ship here.
- Runs on different members can now overlap in one worktree. A queued command keeps its member awake and checks whether it needs to resume before starting. Local snapshots and copy-back still take turns.

## 0.7.3 - 2026-12-01

- Short commands no longer hang waiting for the memory sampler. If the runner stalls during cleanup, boatparty reports the command's exit status and a cleanup error after ten minutes.

## 0.7.2 - 2026-12-01

- Commands from one worktree can share a borrowed member until its last live lease ends. `sync`, `pipe`, `fetch`, `forward`, `expose`, `desktop` and `service` now accept `--member NAME` alongside `run`, `serve` and `shell`.

## 0.7.1 - 2026-12-01

- When your checkout differs from the base ref, `base status` identifies the checkout, saved base commit and ref used for staleness checks. The stale-base notice in `status` and `init` includes the same context.

## 0.7.0 - 2026-12-01

- Start a command in the background with `run --detach`, then follow it with `jobs`, `logs [-f]`, `wait` and `status`. Detached runs have a deadline (`--timeout`, default from `[run] timeout_seconds`, 3600 seconds) and survive closing the terminal, as long as the submitting computer stays on.
- `shell`, `run` and `serve` accept `--member NAME` to use a specific pool member, leased and released like any other. `pool warm` prepares a fully restored spare member.
- When boat stops a sandbox under a running command, boatparty reports `sandbox_stopped` instead of a bare SSH failure. A restore that boat reports as missing a file now goes straight to recovery instead of stalling.
- Base staleness compares Git object IDs of each configured input against the base ref, so unchanged files are no longer reported stale. `base status --why` shows both IDs.
- With `auto_refresh = false`, no background base refresh runs or reports failures. Refresh failures show their time, trigger and error, and clear after 24 hours or a successful build.
- Inspect the builder with `base shell`. List paths in `[base] forbid` to refuse publishing a base that contains them.
- `env apply --recreate` replaces selected members that cannot receive the project environment. The installers always fetch the current latest release.

## 0.6.3 - 2026-12-01

- Fixed missing variables and secret files on members restored from a base. In a project with a named environment, the builder now uses a temporary, credential-disabled environment. Boatparty deletes it before warm-up. A member restored from that base can receive its own environment.
- After upgrading a project with a 0.6.x no-env base and a named environment, preserve sandbox-only files, run `boatparty base rm`, then `boatparty base build`. Run `boatparty rm MEMBER` for each affected pool or gate member and rerun the command that uses it. New members start blank until a compatible base exists.
- `env status` and `env apply` identify variable names as pin configuration and report whether delivery is withheld or unverified. Doctor reports unverified member delivery when environment settings permit secrets.

## 0.6.2 - 2026-12-01

- `secret set`, `env status` and `doctor` warn when a project environment stores secrets but withholds them from sandboxes, and show the secrets-only repair command. Environments created by `secret set --create` in 0.4.0 through 0.5.4 have this problem.
- Environment reports flag legacy builders that could receive secrets during a global boat upgrade, and `env apply` no longer suggests one. After repairing an environment, do not run an unfiltered `boat env upgrade` while a builder from before 0.6.1 is still pinned to it: retire that builder and its base, apply the environment to members one at a time, and rebuild the base.

## 0.6.1 - 2026-12-01

- 0.6.0 was tagged but never published because its macOS build failed a test. Its changes ship here, with `fetch --move` fixed for sandbox paths that pass through a symlinked directory.
- Security fix: base builders were created with the project's sandbox environment attached, so a build step could write environment variables or secret files into a saved base. Builders now always start without an environment, and new members no longer start from bases built before 0.6.0. Run `boatparty base build` once per project after upgrading, or new members start blank. If your project has a sandbox environment, also delete any old base you suspect holds a secret.
- A command that succeeded keeps its exit status when its scratch directory cannot be fully removed, for example because a mount is still busy. Cleanup stays on one filesystem and prints one warning instead of failing with "command lost".
- Run summaries include sampled peak sandbox memory, total memory, OOM kills since the previous observation and checkout disk space. The default cache floor is 20% of disk capacity, capped at 25 GB. Environment and cache pressure warnings repeat at most once per member per UTC day.
- Discover live standalone forwards with `url` and `status`.
- Manage detached helpers with `service up|down|status`, use persistent scratch with `[run] state_dir = true`, and collect files repeatedly with `fetch --merge --move`. See the new long-running helpers guide.
- Order setup and ensure steps with `before` or `after`. Steps have a documented 600-second limit that `timeout_seconds` overrides, and a timeout names the step.
- Creating a secrets-only environment enables secret delivery explicitly. A no-env member still needs recreation to receive secrets, even if boat reports a new pin after a resume.
- Seed a fresh base builder from a verified clean member with `base build --from MEMBER`.

## 0.5.4 - 2026-11-30

- Layered presets now warm every configured stack and combine their stale inputs, output directories and cache directories. Built-in warm-ups explain skipped builds.
- A base rebuild keeps recent incremental caches when the build has nothing to recompile. Configured age and free-space limits still apply.
- Status, pool, run and serve report members that predate the current base, including rebuilds at the same commit. Their JSON output includes `base_warning`.

## 0.5.3 - 2026-11-27

- Killing `serve` or `forward` releases its local ports even when a browser or another TCP client still has a forwarded connection open. You can restart on the same fixed port.
- Cancelling a serve, gate, pipe, or base build as its command starts now stops the command even if its process group is still being created.

## 0.5.2 - 2026-11-27

- Projects without a configured sandbox environment no longer warn about drift when a member is on boat's default environment (`base` v1).

## 0.5.1 - 2026-11-26

- Local forwards now publish `http://localhost:PORT` and listen on both `127.0.0.1` and `::1` when IPv6 is available. If you pinned `127.0.0.1` in CORS or auth configuration, add the localhost origin or pass an explicit bind address to keep the old URL.
- `boatparty url [REMOTEPORT]` exits 1 when no running serve matches. Tool failures still exit 125.

## 0.5.0 - 2026-11-26

- Discover running serve forwards from another process with `boatparty url [REMOTEPORT]` or `status`. Duplicate serves report the existing port holder.
- Runs sharing a workspace serialize through copy-back. Sync and serve startup wait for an active run. Manual sync can still update a running dev server.

## 0.4.0 - 2026-11-26

- Manage environment variables with `secret set KEY` (stdin), `secret rm KEY` and `secret list`. Add `--create` to configure a new secrets-only environment. New keys include `environment.read` and `environment.write`.
- Inspect member pins with `env status` and upgrade selected members with `env apply [MEMBER|--all]`. Status, pool, run and serve flag stale environments.
- Built-in presets skip empty checkouts. Ensure supports `requires` and honors a passing first check.
- `serve --forward auto:PORT` and `forward PORT --local auto` choose a free local port. Serve exports `BOATPARTY_FORWARD_URL`, `BOATPARTY_FORWARD_URLS` and `BOATPARTY_FORWARD_<REMOTEPORT>_URL` before expanding `[run.env]`.
- Seed gate files with `pipe --gate` and inspect them with `shell --gate`.
- Creating or resuming a member prints one notice per project per UTC day when included VM time is exhausted.

## 0.3.0 - 2026-11-26

- `run` reattaches to the original command after an SSH drop, preserving output and exit status. A disconnected client has ten minutes to return before the supervisor stops the command group.
- On Unix, `run` replaces a stale SSH control master that refuses a new session.
- Run summaries include CPU steal, start queue time, bring-up wait time and recovery. The Bun preset checks transitive packages in isolated installs.
- Cache entries expire after three days by default. Under disk pressure, boatparty evicts the least recently used entries after a run.
- Idle desktop streaming shuts down in the background. Use `desktop --open` to view the sandbox or `serve --desktop` to run a GUI application.
- Cold commands wait for file restore. Bring-up reports the current step, holder PID and failure to waiting clients.
- Direct SSH continues on degraded members. Hosting and desktop access can repair the provider tunnel with a reboot.
- Stuck members try a snapshot restart before replacement. The Rust preset invalidates affected outputs after a restart or machine move.
- `gate` checks a commit on a dedicated warm member and returns file edits as a patch.
- `[base] auto_refresh` allows a new member created from a stale snapshot to start one background base rebuild.

## 0.2.2 - 2026-11-20

- The Windows installer now offers to install missing Git and OpenSSH tools. It also offers the boat CLI for interactive sign-in. Unattended installs can opt in to required tools with `BOATPARTY_PREREQUISITES=Install`.
- The installer downloads files with `curl.exe` when available and verifies the release checksums before installing.

## 0.2.1 - 2026-11-20

- Windows x64 and Arm64 clients can now sync Git checkouts, run commands with copy-back, open interactive shells and manage boat sandboxes. Install from PowerShell with `irm https://boatparty.ashray.xyz/install.ps1 | iex`.
- Windows uses Git for Windows, the OpenSSH Client optional feature and user-specific ACLs for credentials. Each SSH operation opens its own pinned connection. Ctrl-C stops the remote command and returns 130.

## 0.2.0 - 2026-11-17

Breaking: the commands are plain verbs now. The old names are gone (no aliases):

| Before | Now |
| --- | --- |
| `cheers` | `run` |
| `cruise` | `serve` |
| `board` | `shell` (`shell -- CMD` runs one command without syncing) |
| `load` | `sync` |
| `launch` | `start` |
| `dock` | `stop` |

`pipe`, `fetch`, `forward`, `expose`, `base`, `pool` and the rest keep their names. In `--json`, the `kind` of a `shell -- CMD` result is `shell` (was `board`).

- `boatparty login --create-key` creates a boat API key with exactly the permissions boatparty needs, through the signed-in boat CLI, and stores it; the key passes through a pipe only. `doctor` now points to it. `--key-stdin` still stores a key you already have.
- The installer needs only `curl`; it no longer uses the GitHub CLI.
- The README and docs lead with the agent use case and say plainly that boatparty is for boat.dev users.

## 0.1.5 - 2026-11-15

- boatparty now uses boat's extra (paid) starts when the account has them on: once the included starts are used up it starts anyway and says so on stderr with the price, instead of refusing. `[account] paid_starts = false` (or `boatparty limits set account paid_starts=false`) turns that off. `boatparty limits` shows whether the next start is paid.
- `boatparty limits starts` shows boatparty's own start ledger: starts per rolling minute, hour and day, per project, next to boat's account totals (the gap is starts made elsewhere, such as CI or other tools), each start's time, and when the windows free up over the coming hours.

## 0.1.4 - 2026-11-15

- A member whose file restore is stuck is no longer deleted when no replacement can start today (the day's start window is full): it keeps serving commands, with one note, and is replaced at the first start that can be made.

## 0.1.3 - 2026-11-15

First published release: warm boat.dev sandbox pools for any Git project. (Tags `v0.1.0` to `v0.1.2` were cut but never published: their macOS builds exposed test portability bugs, timing races and an unsigned x86_64 binary, all fixed here.)

- `cheers` syncs the working tree as a thin Git pack (HEAD only by default), runs one command with live output and its real exit code (125 when boatparty itself failed), and applies the command's file changes back; large packs and patches travel by signed URL.
- `launch`, `load`, `board` (a shell or one command, with your Git identity, an optional GitHub token and `[run.env]`), `pipe` (a command fed standard input that is never recorded), `fetch`, `dock`, `status`, `rm`.
- `cruise` runs a server until cancelled, with port forwards and a ready port; `forward` holds a local forward and reconnects when its connection drops; `expose` publishes a gated public URL (`--hide` takes it down).
- Per-project pools with workspace affinity, one start ledger for the account, idle stop after `idle_minutes`, and every limit in `~/.config/boatparty/account.toml` (`limits`, `limits set`, `pool`, `pool prune`, `release`, `assign`).
- `boatparty.toml` with presets for Rust, Node, pnpm, Bun, Python and Go; setup and ensure steps; `[sandbox] remote_path` for the checkout's location.
- Base snapshots (`base build|status|rm`) so new sandboxes start with dependencies built; rebuilds replace the base only once the new save is ready.
- GitHub seeding: a sandbox fetches pushed commits from GitHub itself on its first sync and after large pulls; `BOATPARTY_GITHUB_TOKEN` or `BOATPARTY_GITHUB_TOKEN_COMMAND` can supply a narrower token than the `gh` login.
- Self-repair: sandboxes whose file restore stalls are replaced, build caches a restore left unreadable are dropped, and member repositories are pruned daily.
- `--json` on every command (`docs/json.md`), `doctor`, `log`, and `boatparty skill` for coding agents.
- Install with `curl -fsSL https://boatparty.ashray.xyz/install.sh | sh` (macOS and Linux, arm64 and x86_64).
