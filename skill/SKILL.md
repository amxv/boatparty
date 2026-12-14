---
name: boatparty
description: Build, test and run a Git project on a boat.dev Linux sandbox with the boatparty CLI instead of this computer. Use for compiles, test suites, dev servers and anything that needs Linux x86_64, whenever the project has a boatparty.toml or the user asks for remote builds.
---

# boatparty

This skill matches boatparty {{version}}.

boatparty mirrors this Git checkout to a warm boat.dev sandbox, runs a command
there with live output and its real exit code, and brings the command's file
changes back. Sandboxes are Linux x86_64 (Ubuntu 24.04), whatever this computer
is. `boatparty <command> --help` documents every command.

On Windows use Git for Windows and the Windows OpenSSH Client. Pass Linux paths and Bash syntax to remote commands. Ctrl-C cancels a run. Windows opens a fresh SSH connection for each operation.

## The six everyday commands

| Command | Plain meaning |
| --- | --- |
| `start` | Start this workspace's sandbox (create or resume it) |
| `run` | Sync, run one command, stream its output, apply its file changes back |
| `sync` | Sync the working tree only |
| `serve` | Run a long-lived process (a dev server) until cancelled |
| `shell` | Open a shell in the checkout, or run one command there without syncing |
| `stop` | Stop the sandbox; its disk is kept |

## The loop

```bash
boatparty init                        # once per repository: writes boatparty.toml
boatparty run -- cargo test        # every word after -- is quoted
boatparty run --sh 'make 2>&1 | tail -n 20'   # one shell line
boatparty run test                 # a [commands] entry, or the script runner
boatparty sync                        # sync without running anything
boatparty serve --forward 3000:3000 -- npm run dev   # through gg_process or similar
boatparty status                      # this project's sandboxes
boatparty limits                      # starts, running sandboxes, caps
```

- `run` exits with the command's own status. **Exit 125 means boatparty or
  the sandbox failed, not the command**: retry once, then report it as an
  infrastructure problem, never as a failing test.
- A dropped SSH session during `run` reconnects for up to ten minutes.
  Output resumes at the last received byte. If the command is reported lost,
  check for side effects before repeating it.
- stdout is the command's, byte for byte. boatparty's own messages go to
  stderr as `boatparty: ...`. `--json` (before the command) gives JSON instead.
- Edit locally; the next `run` syncs. Ignored files never leave this
  computer, and changes the command makes to tracked or untracked files come
  back. Ignored build outputs stay on the sandbox: get one with
  `boatparty fetch target/release/app [dest]`.

## Sharing a workspace between agents

- Use `boatparty url [REMOTEPORT]` to find existing serve and standalone forwards. Exit 1 means no running forward matches the workspace and optional remote port. Tool failures exit 125. `--json` includes the local URL, remote port, holder PID and start time. `status` groups servers by member.
- Run, sync and serve startup take turns on each member. Different members can run concurrently from one worktree. Local snapshots and copy-back share a worktree lock. A run holds its turn through copy-back. A waiting command reports the holder and takes its snapshot when admitted.
- Once a serve starts, other commands can run beside it. Send edits with `boatparty sync` for the dev server to reload. Keep server-generated files in ignored directories when possible.
- Reuse the URL if another serve holds the port. Stop the owning process to free it. Stop and release refuse busy members. Gate can run independently on its dedicated member.

## Starts are scarce

Every create or resume is a start, and the account has a few per minute,
hour and day. Do not `stop` between commands: a sandbox stops by itself 5
minutes after its last command ends and costs nothing while stopped. Do not
start one only to check that it works. `boatparty limits` shows what is left.
When the account's included starts are used up and boat's extra starts are
on, starts cost money (boatparty prints a `paid start` note); avoid them.

## Secrets

Never put a secret in a command line: it lands in the run log. Pass it on
standard input with `pipe`, which runs one command in the checkout without
syncing and records nothing of the input:

```bash
printf '%s\n' "$TOKEN" | boatparty pipe -- sh -c 'cat > ~/.app-token'
```

## Project settings (boatparty.toml)

- `[commands]` names lines for `run NAME [args]`; `[run] script` (for
  example `"bun run"`) runs package scripts by name: `run check:rust`.
- `presets = ["rust"]` (also node, pnpm, bun, python, go) install
  dependencies once, keyed by the lockfile. `boatparty preset show rust`,
  `boatparty preset eject rust` to edit one, `boatparty config show --resolved`
  for the effective settings, `boatparty config validate` after edits.
- `[run] git_identity` (on by default) lets commands commit as the local user.
  `[run] github_token = true` lets git on the sandbox reach private GitHub
  repositories over HTTPS with `gh auth token`, for the command's lifetime
  only. Both also apply inside `shell`, with `[run.env]`. A narrower token
  can come from `BOATPARTY_GITHUB_TOKEN` or `BOATPARTY_GITHUB_TOKEN_COMMAND`. Go private modules
  also need `GOPRIVATE` in `[run.env]`.
- `boatparty gate [--commit REV | --default-branch]` runs the committed
  `[gate] command` on the project’s dedicated member. Override it with
  `gate test` or `gate -- make check`. Gate edits come back as a patch path.
  A second concurrent gate reports `gate_busy`.
- `boatparty base build` saves a snapshot with dependencies built, so new
  sandboxes start warm. `boatparty base status` says how stale it is. Set
  `[base] auto_refresh = true` to refresh a stale base in the background
  when a new sandbox starts from it. Refreshes use the normal start ledger.
  Presets warm each stack in order. A project `[base] warm` replaces the
  combined warm-up. Settling retains caches within the configured age and
  disk limits. Put dependencies required on existing members in `[[ensure]]`.
  Status, pool, run and serve identify members behind the current base.
  When recreation is requested, preserve sandbox-only files, remove the old
  member with `boatparty rm MEMBER`, then start a new member from the base.

Every command that starts, resumes or adopts a member (including `shell`,
`pipe` and `--member`) waits until its files are fully restored, printing
`restoring: N of M entries` progress, so the first command after a stop can
take minutes. When another
client is bringing up the member, its PID and step appear in the wait message.
A degraded tunnel still allows direct SSH. Snapshot recovery for a stuck
member can discard remote writes made since that snapshot. A stop boat
cannot finish (its disk saves fail) is never forced for a member:
`status` reports it as `stop stuck`, and a command that needs the member
fails with `stop_timeout`. Only run the `boatparty stop --force NAME` it
names if the user agrees: it discards writes made on the sandbox after its
last completed snapshot. A `base build` that fails with `stop_timeout`
forced its builder and replaces it on the next build.

## Cautions

- Do not run `rm`, `pool prune`, `base rm` or `limits set` unless the user
  asks. They delete sandboxes or change account limits.
- `boatparty desktop --open` opens the streamed desktop. Treat its signed URL as a password. Use `serve --desktop` to start a GUI app.
- Run summaries report CPU steal. At 15% or more, host contention can cause timing-sensitive failures.
- `serve --forward LOCAL:REMOTE` publishes `http://localhost:LOCAL` on both loopbacks by default. When IPv6 is unavailable, boatparty prints a note and listens on IPv4 only. `boatparty expose PORT` gives a token-gated public URL instead
  (the server must listen on 0.0.0.0, or add `--localhost`); it is printed
  only on stdout, so treat it like a password. `expose PORT --hide` takes it
  down.

## Project environments, servers and gate files

- Manage environment variables with `secret set KEY` (stdin), `secret rm KEY` and `secret list`. Add `--create` to configure a new secrets-only environment. New keys include `environment.read` and `environment.write`.
- If secrets are stored but absent, run `boatparty doctor` in the project to check the environment switches. Test variable and file presence inside the member to verify delivery. Preserve needed files and retire any legacy base and builder pinned to the environment before a global Boat upgrade. Use the printed secrets-only repair and `boatparty env apply MEMBER` for scoped upgrades.
- Inspect member pins with `env status` and upgrade selected members with `env apply [MEMBER|--all]`. Status, pool, run and serve flag stale environments.
- Built-in presets skip empty checkouts. Ensure supports `requires` and honors a passing first check.
- `serve --forward auto:PORT` and `forward PORT --local auto` choose a free local port. Serve exports `BOATPARTY_FORWARD_URL`, `BOATPARTY_FORWARD_URLS` and `BOATPARTY_FORWARD_<REMOTEPORT>_URL` before expanding `[run.env]`.
- Seed gate files with `pipe --gate` and inspect them with `shell --gate`.
- Creating or resuming a member prints one notice per project per UTC day when included VM time is exhausted.

On a warm connection the environment check uses local observations. Run `env status` after external changes. `env apply` reports which members need recreation. `requires` paths are relative to the ensure directory and any matching file enables the step.

## Long-running helpers and artifacts

- Per-command RAM `TMPDIR` expires at exit (it stays while a daemon the command started still uses it). Ctrl-C stops the command's whole session; a daemon that called `setsid` keeps running. Set `[run] state_dir = true` (default false) and keep durable scratch, mounts and sockets under `$BOATPARTY_STATE_DIR`.
- Configure `[[service]]` with name, start, check and stop. Use `service up|down|status [NAME]`. A helper gets its own session and persistent TMPDIR. Ports default to empty. `autostart = true` starts it during preparation. `keep_awake = true` keeps a healthy member running and **costs VM time**. Both default to false.
- For repeated screenshots use `fetch --merge --move shots evidence/`. Both flags are opt-in. Merge preserves local-only files. Move removes unchanged source files only after verified installation.
- An ensure step's `check` must pass after its run; a run that leaves it failing runs again with `BOATPARTY_ENSURE_REPAIR=1` and then fails the step. Setup steps wait while a sandbox is still restoring.
- The first command of each boot checks the apt state and repairs a package database a restore left inconsistent (`apt-get -f install --no-remove`); no `[[setup]]` step is needed for that. `apt state still inconsistent` means the repair failed and apt installs will fail.
- Setup and ensure default to layered file order and 600 seconds per step. Use `before = "pnpm-install"`, `after = "tools"` or `timeout_seconds = 1800` on the step.
- In a project with a named environment, preserve sandbox-only files and replace a 0.6.x no-env base with `base rm` and `base build`. Remove and recreate affected members.
- A new base builder starts blank by default. In projects without a named environment, `base build --from MEMBER` requires a stopped source created without an environment and a fresh builder slot. Never seed with project credentials on disk.

## Jobs, spares and base inspection

- Use `run --detach --timeout 7200 -- CMD` for finite jobs. `jobs` and `status` show their state. `logs JOB -f` follows output and `wait JOB` returns its exit code. The command timeout defaults to 3600 seconds, configurable with `[run] timeout_seconds`. Keep the client machine on for heartbeat and copy-back.
- `pool warm` prepares a free, hydrated member on request. Use `--member NAME` on run, serve, sync, shell, pipe, fetch, forward, expose, desktop or service. Repeat the flag from the same worktree to run beside a server or fetch its artifacts. Other worktrees can borrow the spare after the last live lease ends. A confirmed stop under a command is a sandbox failure. An SSH session alone does not extend Boat's deadline.
- An explicit `[base] stale_inputs` replaces preset defaults. `base status --why` compares object IDs from the saved base commit and the locally resolved base ref. When your checkout differs, `base status` identifies your checkout and the commits used. `base shell` opens the isolated builder. `[base] forbid = ["~/.aws/credentials"]` (default empty) checks literal paths before saving.
- `env apply MEMBER --recreate` discards the member disk and provisions its replacement. Preserve needed files and use it only when explicitly requested.
