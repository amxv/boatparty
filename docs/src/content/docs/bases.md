---
title: Base snapshots
description: Save a warm snapshot of your project with dependencies installed and code built, so every new sandbox starts ready instead of installing and compiling from scratch, and keep it fresh automatically.
order: 24
category: Guides
summary: base build, base status, base rm and automatic background refresh.
---

Every new sandbox starts empty. Its first command has to receive the whole project, install every dependency and build everything from scratch. For a small project that takes seconds. For a large Rust workspace or a big monorepo it can take many minutes, and it happens again every time the pool grows or a sandbox is replaced.

A **base** fixes that. It is a saved snapshot of a fully warmed-up sandbox: project synced, dependencies installed, code compiled. New members start from it and only need to catch up on what changed since.

The base is optional. Without one, everything still works; new sandboxes are just slower on their first command.

## Building a base

```bash
boatparty base build
```

`base build` does this:

```mermaid
flowchart LR
    A["Bring up the builder<br/>bp-app-builder"] --> B["Sync the base ref<br/>(default: origin's default branch)"]
    B --> C["Run setup and<br/>ensure steps"]
    C --> D["Run [base] warm<br/>(for example cargo build)"]
    D --> E["Settle the checkout,<br/>wait for files, stop"]
    E --> F["Save as snapshot<br/>bp-app"]
    F --> G["Record it:<br/>new members start from it"]
```

1. Brings up the project's **builder** sandbox, `bp-<project>-builder`. The builder is never leased to a workspace, does not count against `max_sandboxes`, and is kept stopped between builds, so the next build is incremental too.
2. Syncs the **base ref** in the project's history mode. By default that is the repository's default remote branch (`origin/HEAD`, else `origin/main` or `origin/master`), or HEAD if there is no remote. Set `[base] ref` to choose another.
3. Runs the setup and ensure steps (installing dependencies).
4. Runs the `[base] warm` command, which builds everything the usual commands build. Each built-in preset has one; for example the `rust` preset runs `cargo build --all-targets` and `cargo test --no-run`.
   Multiple presets contribute their warm commands in order. Each built-in preset reports when it skips its build. A project-level `warm` replaces all preset warm commands. A successful warm-up with no output produces a note so you can check the expected artifacts.
5. Settles the checkout, waits until the builder's files are completely stored, and stops it.
6. Saves it at boat as the snapshot `bp-<project>`.

The new base is recorded only once the snapshot is ready, so a failed build leaves the previous base in use.

### When the builder cannot stop

boat saves a sandbox's disk before every stop. When those saves keep failing, the stop does not finish, and a builder stuck that way never saves a base again. `base build` waits up to 10 minutes for its builder to stop. Past that, or as soon as boat gives up on the stop, it forces the stop and fails with `stop_timeout`:

```text
boatparty: error: bp-app-builder (bx_b) did not finish stopping: it has been stopping for 10 minutes and the provider's save of its disk keeps failing (snapshot upload failed). boatparty forced it to stop; its warm-up was not saved and the base was not changed
```

A forced stop keeps the builder's last completed snapshot and loses what was written after it. For a builder that is only the warm-up this build had not saved yet; the previous base stays in use.

The next `base build` replaces a builder whose stop had to be forced, is still stuck, or keeps failing at boat. It creates a new builder the usual way (without secrets, as below), which starts blank, so that build is cold and syncs from scratch. The old builder is deleted once the new base is saved; if that delete fails, the next successful build or `base rm` tries again. `base status` lists both. The builder starts without the project's environment secrets. Any files your warm command or setup steps write can enter the snapshot. Setup and ensure steps have a 600-second default timeout. Set `timeout_seconds = 1800` on a step that needs longer.

## What a base changes

A member created while the project has a base starts from that snapshot instead of an empty machine:

- Dependencies are already installed; ensure steps see unchanged inputs and skip.
- Build outputs are already there, so the first build is incremental.
- The first sync sends only what changed since the base commit, not the whole project.

Existing members keep their own disks. Put tools, images and dependencies that every member needs into `[[ensure]]` steps with a presence or version check. Use `[base] warm` for build outputs that new members can reuse.

After a rebuild, `status`, `pool`, `run` and `serve` warn when a member was created blank or from an earlier base, even at the same commit. Older or adopted members without a recorded base can show an unknown origin. To replace one, first save any files you need from its sandbox disk. Run `boatparty rm MEMBER` in the project. The next newly created member starts from the current base. A workspace can also acquire an existing free member, whose base you can check with `boatparty status`.

A rebuild uses the configured cache age and free-space limits. A no-op build keeps recent incremental caches within those limits.

## Checking how fresh it is

```bash
boatparty base status
```

Without a base:

```text
project hello-api has no base
new sandboxes build their dependencies on their first command; `boatparty base build` saves a base they start from instead
saved snapshots: 5 used of 10 included
```

With one, it reports the snapshot, the ref and commit it was built from, its age and size, how many commits the ref has gained since, and whether any of its **stale inputs** changed:

```text
base bp-app: origin/main at 4c1e9a2b1f (head history), built 2 days ago, 1.8 GiB
12 commits behind origin/main; changed: Cargo.lock
stale: Cargo.lock changed since the base; `boatparty base build` refreshes it
saved snapshots: 6 used of 10 included
```

A base is **stale** when any of these is true:

- a file listed in `[base] stale_inputs` (typically lockfiles) differs between the base commit and the ref;
- the ref is `max_commits_behind` commits or more ahead (default 50);
- the base is `max_age_hours` old or older (default 168, one week);
- the base commit is missing from your local repository.

Staleness is judged with local refs only. Run `git fetch` first if you want it compared with the latest upstream branch. `boatparty status` also mentions the base, and the snapshot allowance of your boat plan is shown at the end.

## Refreshing it automatically

You can let boatparty rebuild a stale base in the background:

```toml
[base]
auto_refresh = true       # default false
max_commits_behind = 50
max_age_hours = 168
```

With `auto_refresh` on, whenever a new member is created from the base, boatparty checks the base's freshness in a detached helper process, and if it is stale, starts one background `base build`. The command that created the member does not wait; it carries on immediately. New members keep using the current base until the rebuild finishes and replaces it.

The background refresh uses the builder, the normal start ledger, reserves and running limits, like a manual build. You can follow it in:

- `boatparty base status` and `boatparty status`, which report a refresh in progress and the last refresh failure;
- the log file `base-refresh-<project>.log` in boatparty's state directory, with timestamps and outcomes.

A first base must still be built by hand with `boatparty base build`; auto-refresh only refreshes an existing one.

## Removing a base

```bash
boatparty base rm                  # delete the snapshot, its record and the builder
boatparty base rm --keep-builder   # keep the stopped builder, so a later build is incremental
```

`base rm` also deletes builders already replaced because they could not stop, even with `--keep-builder`.

New members then start empty again. Existing members are not affected.

## Configuring the base

All in `boatparty.toml` (or a preset), under `[base]`:

| Key | Default | Meaning |
| --- | --- | --- |
| `warm` | from the preset | Shell commands that build everything, run after the steps |
| `stale_inputs` | from the preset | Files whose change makes the base stale, usually lockfiles |
| `ref` | the default remote branch, else HEAD | The Git ref the base is built from |
| `auto_refresh` | `false` | Rebuild a stale base in the background after a member is created from it |
| `max_commits_behind` | 50 | Commits behind the ref that make the base stale |
| `max_age_hours` | 168 | Age in hours that makes the base stale |

A `warm` command that should do nothing in some checkouts can exit early, as the built-in ones do:

```toml
[base]
warm = '''
[ -f Cargo.toml ] || exit 0
cargo build --locked --all-targets
cargo test --locked --no-run
'''
stale_inputs = ["Cargo.lock", "rust-toolchain.toml"]
```

## When a base is worth it

| Project | Base? |
| --- | --- |
| Small project, dependencies install in seconds | Not needed |
| Large Rust, C++ or Go build | Yes: the first build on a new member is the slow part |
| Monorepo with heavy `node_modules` | Yes |
| Many short-lived worktrees (agents) | Yes: each new worktree may need a new member |

## Builder environment history

In a project with a named environment, boatparty creates an empty v1 environment marked safe for third parties, checks that all credential types and proxy AI credentials are disabled, and creates the blank builder on it. Boatparty deletes this temporary environment before warm-up, so an environment-wide upgrade cannot add secrets to the builder. Before warming and before saving, boatparty checks the original sandbox identity, creation label, pin and retirement of the temporary environment. A project without a named environment uses a `noEnv` builder. Its snapshot can only serve members that also request no environment.

If you add a named environment to a project with a no-env base, or upgrade a project with a 0.6.x no-env base, follow the [base replacement steps](/docs/secrets-and-environments#replacing-a-06x-no-env-base).

Before changing secret delivery or upgrading member pins, check for a legacy builder on the named environment. A provider-wide upgrade can re-pin that builder even while stopped. See [Repairing withheld secrets](/docs/secrets-and-environments#repairing-withheld-secrets-after-upgrading-boatparty).

By default, the first build creates a blank builder and later builds reuse its disk. In a project without a named environment, to seed a new builder, run `boatparty base build --from MEMBER` with an idle, stopped member created with verified no-environment history. The command uses a temporary saved snapshot, which requires snapshot capacity. It refuses members created with a named environment, members whose environment history is unknown and projects with an existing builder. The source disk can still contain credentials written by your own commands. Inspect it before using it as a shared base.

### Inspecting base contents

`base status --why` shows the saved commit and current ref's object ID for each configured input. An absent path appears as `absent`. An explicit project list, including `stale_inputs = []`, replaces all preset defaults. Status uses the recorded base ref unless the project configures a ref.

When your checkout differs from the base ref, `base status` names your branch (or detached HEAD) and commit, the saved base commit, and the locally resolved ref used for the comparison. For example, on `main` with `[base] ref = "origin/feature"`, the second ID in each `--why` row comes from `origin/feature`. Uncommitted edits do not affect those IDs. The stale-base notice in `status` and `init` includes the same context.

Use `base shell` to inspect the builder or `base shell -- ls -la` to run a single command there. This takes the builder lock and resumes or creates an isolated builder. Edits can enter a subsequent base build. To refuse publication when a path exists, set `[base] forbid = ["~/.aws/credentials", ".env"]` (default empty). Paths are literal, absolute, home-relative or relative to the checkout. The check includes dangling symlinks and fails if inspection fails. It runs after settle and hydration, immediately before stop.

Automatic refresh defaults off. Enable it with `[base] auto_refresh = true`. An enabled project's status shows a background failure with its UTC timestamp, triggering creation and underlying error for 24 hours or until a successful build.
