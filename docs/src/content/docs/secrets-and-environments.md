---
title: Secrets and environments
description: Give sandbox commands API keys and other secrets safely, with project secrets in a boat environment, one-off input through pipe, and plain settings in [run.env]; and keep every sandbox on the latest environment version.
order: 25
category: Guides
summary: secret set, env status, env apply, pipe for one-off input, and [run.env] for plain settings.
---

Commands on a sandbox often need configuration: a database URL, an API key for integration tests, a feature flag. boatparty offers three places for it, depending on how sensitive it is and how often it is needed.

| What | Where | Example |
| --- | --- | --- |
| Plain, non-secret settings | `[run.env]` in `boatparty.toml` (committed) | `RUST_BACKTRACE = "1"` |
| Secrets every command needs | A project **environment** at boat, managed with `boatparty secret` | `DATABASE_URL`, `STRIPE_TEST_KEY` |
| A secret one command needs once | Standard input, with `boatparty pipe` | An upload URL, a one-time token |

The rule underneath all three: **a secret never goes in a command line.** Command lines are recorded in `runs.jsonl`, shown in `boatparty log`, and visible in process lists.

## Plain settings: [run.env]

`[run.env]` exports variables to every command, step and shell on the sandbox:

```toml
[run.env]
RUST_BACKTRACE = "1"
NODE_OPTIONS = "--max-old-space-size=4096"
PATH = "$HOME/.local/bin:$PATH"
```

Values are expanded by bash in the checkout, so `$HOME`, `$PWD` and other variables work. A value that names its own variable (like `PATH` above) extends the value from earlier layers (presets) instead of replacing it. `boatparty.toml` is committed, so keep secrets out of it. See [the `[run.env]` reference](/docs/configuration#runenv).

## Project secrets: secret and environments

Boat stores secrets in **environments**: named, versioned sets of variables (and optionally secret files, repository access and more) that it makes available to sandboxes attached to them. By default, boatparty creates sandboxes **without any environment**, so none of your account's stored secrets reach a project's sandboxes unless you choose so.

### Creating a project environment

The quickest way to give a project secrets is to let boatparty create a dedicated, secrets-only environment named after the project:

```bash
boatparty secret set --create DATABASE_URL < database-url.txt
```

```text
hello-api v1: updated DATABASE_URL
```

With `--create`, when the project has no environment yet, boatparty:

1. creates a boat environment named after the project, with only secret injection enabled;
2. sets `[sandbox] environment = "hello-api"` in your `boatparty.toml` (commit this change);
3. stores the variable.

To use an environment you already manage at boat (with `boat env`), set its name yourself instead:

```toml
[sandbox]
environment = "ci"
```

### Setting, removing and listing secrets

```bash
boatparty secret set DATABASE_URL < database-url.txt
op read "op://Dev/stripe/test-key" | boatparty secret set STRIPE_KEY
boatparty secret rm STRIPE_KEY
boatparty secret list
```

```text
DATABASE_URL
STRIPE_KEY
```

- The value always comes from **standard input**, never from an argument, so it cannot leak into shell history. `secret set` refuses to read from a terminal; redirect a file or pipe it in.
- The value must be UTF-8 and is stored **exactly** as given, including a trailing newline. Use `printf '%s'` rather than `echo` if the newline matters.
- Variable names use letters, digits and underscores, starting with a letter or underscore.
- `secret list` and `env status` show **names only**, never values.

Each change creates a new version of the environment (`v1`, `v2`, ...).

Managing secrets needs the `environment.read` and `environment.write` permissions on your API key. Keys created by `boatparty login --create-key` since 0.4.0 have them; run it again if `doctor` reports a missing permission.

### Environment versions and pins

Here is the subtle part. A sandbox is **pinned** to the environment version that was current when it was created. When you change a secret, existing sandboxes keep the old version until they are upgraded:

```mermaid
sequenceDiagram
    participant You
    participant Env as Environment app (at boat)
    participant M1 as bp-app-1
    participant M2 as bp-app-2
    Env->>M1: created on v1
    You->>Env: secret set API_KEY (now v2)
    Note over M1: still pinned to v1
    Env->>M2: created on v2
    You->>Env: boatparty env apply --all
    Env->>M1: upgraded to v2
```

boatparty notices the difference and warns you. `status`, `pool`, `run` and `serve` flag a member whose pin is not the latest version of the project's environment:

```text
boatparty: bp-app-1: env: app v1 (expected app v2); see boatparty env apply
```

If you omit `[sandbox] environment`, boat reports the default pin as `base` v1. Boatparty treats that pin as current and still flags a member on another named environment.

On a warm connection, `run` compares against the last version boatparty saw, so it stays fast. After changing an environment outside boatparty (for example with `boat env`), run `boatparty env status` to refresh what boatparty knows.

### Checking and upgrading pins

```bash
boatparty env status
```

```text
bp-app-1: app v1; pin variables: DATABASE_URL; member delivery: unverified; env: app v1 (expected app v2)
bp-app-2: app v2; pin variables: DATABASE_URL, STRIPE_KEY; member delivery: unverified
```

`env status` lists the pin and its configured variable names. A member with known no-env ancestry can withhold both variables and files even on the current pin. Doctor checks the environment switches. To verify delivery, test in the member without printing the secret, for example `boatparty shell -- sh -c 'test -n "$DATABASE_URL" && test -r "$HOME/service-credentials"'`. Substitute a variable expected to be nonempty and the actual path of a configured file.

### Replacing a 0.6.x no-env base

Projects that use a named environment and built a base with 0.6.1 or 0.6.2 need a fresh builder. After upgrading boatparty:

1. Use `boatparty env status` and `boatparty base status` to identify members and the builder. Preserve sandbox-only files you need before removing them.
2. Run `boatparty base rm` without `--keep-builder`, then `boatparty base build` without `--from`.
3. Run `boatparty rm MEMBER` for each affected pool or gate member. Rerun its original command to create a member from the replacement base and test its variable and file. A pin upgrade cannot repair a no-env snapshot lineage.

### Applying a newer version

```bash
boatparty env apply bp-app-1    # upgrade one member
boatparty env apply --all       # upgrade every member that is behind
boatparty env apply             # upgrade this workspace's member
```

`env apply` asks boat to move each selected member to the latest version, then checks that it really moved. Two cases need more:

- **A member on a different environment** (for example after you changed `[sandbox] environment`) cannot be moved by an upgrade. It needs to be recreated.
- **A scoped upgrade can leave the member on its old version.** Preserve its sandbox-only files before removing it with `boatparty rm MEMBER`. The next command creates a replacement on the configured environment. `boatparty env apply --all` makes individually scoped upgrade requests for eligible members and skips upgrading builders.

### Repairing withheld secrets after upgrading boatparty

Environments created with `secret set --create` in versions 0.4.0 through 0.5.4 can have the third-party safety switch enabled alongside the secrets toggle. Boat stores the values but withholds them from sandboxes. A matching pin and a name in `secret list` can coexist with disabled delivery. Run `boatparty doctor` or `boatparty env status` in the project to check.

1. Run `boatparty env status` and identify any legacy builder pinned to the named environment. Preserve needed files. To retire an old base and its builder, use `boatparty base rm`. Previously saved snapshots retain whatever files existed when saved. If a legacy build may have copied a credential, review snapshots and deployed copies and rotate the affected credential.
2. For a project that should receive **only secrets**, use the repair command printed by doctor. With an environment named `app`, the command is:

   ```bash
   boat env set app --safe-for-third-parties false --secrets true --github false --boat-credentials false --agents-credentials false --proxy-ai-credentials false
   ```

   This creates a new version. If your environment intentionally provides other credentials, review those switches first.
3. Run `boatparty env apply MEMBER` for each intended member, then `boatparty env status`. If the selected member still needs recreation, follow the preservation and replacement steps above. Run `boatparty base build` to replace a retired base with one built on a fresh isolated builder.

**Avoid `boat env upgrade ENV` while a legacy builder is pinned to ENV.** That provider command can upgrade a stopped legacy builder. It can receive variables and files when it next resumes. A saved base is a frozen disk and does not receive new environment versions. A sandbox deployed from it has its own environment settings.

## One-off secrets: pipe

For a secret that one command needs once, feed it on standard input with `pipe`:

```bash
printf '%s\n' "$UPLOAD_URL" | boatparty pipe -- bash scripts/upload.sh
boatparty pipe --sh 'cat > ~/.config/app/token && chmod 600 ~/.config/app/token' < token.txt
```

The input travels inside boatparty's own connection, framed so the end of the input is not confused with the end of the client. It is never written to `runs.jsonl`, `state.json` or any boatparty message. If `boatparty pipe` dies, the sandbox stops the command within seconds even if the input was still open. See [`pipe`](/docs/running-commands#pipe-send-input-to-a-command).

## What boatparty itself keeps secret

boatparty treats these as secrets and never puts them in an argument list, a log, `state.json` or `runs.jsonl`:

- your boat API key;
- GitHub tokens (see [Git identity and GitHub access](/docs/github-access));
- signed upload and download URLs;
- `pipe` input and `secret set` values;
- `expose` and `desktop` URLs, which are printed once on stdout and never stored.

Boatparty keeps the project environment off the base builder. In a project with secrets it attaches a new, credential-disabled environment exclusively to the builder and retires it before warming the disk.

A member created with `noEnv` keeps that protection across resumes. Boat supports choosing a named environment on resume, but its no-env protection is one-way. For these members, `env apply` reports the need for recreation. Preserve any sandbox-only files first. Builders require verified isolation at creation and a matching provider pin. [Boat resume API](https://docs.boat.dev/api/reference/sandboxes/resume-sandbox)

`env apply` reports members needing replacement by name. Preserve any sandbox-only files first. Pass `env apply MEMBER --recreate` or `env apply --all --recreate` to discard incompatible member disks and provision replacements. The default keeps those disks. Builder replacement still uses `base rm` and `base build`.
