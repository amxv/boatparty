---
title: Long-running helpers, devices and artifacts
description: Keep helpers and device state across commands, discover their ports and collect artifacts safely.
order: 30
category: Guides
summary: Detached services, persistent scratch, idle billing and repeated artifact collection.
---

A RAM-backed `TMPDIR` belongs to one command. The runner removes it when that command exits, unless a process the command left running (a daemon it started) still has it as its `TMPDIR`: then the directory stays until that process ends, and a later command removes it. A busy mount can leave its directory behind with a warning. Put mounts, sockets and device state that need to survive the command on the member's persistent disk.

```toml
[run]
state_dir = true
```

The default is `false`. With this setting, steps, commands, pipe and shell receive `BOATPARTY_STATE_DIR`. Its contents survive a stop and resume on the same disk.

## Manage a helper

A project has no services by default. Add one service table per helper. Run `boatparty sync` first when the helper uses scripts from the checkout.

```toml
[[service]]
name = "emulator"
start = "emulator -avd pixel -no-window"
check = "adb shell getprop sys.boot_completed | grep -qx 1"
stop = "adb emu kill"
ports = [5554]
autostart = false
keep_awake = false
```

`boatparty service up emulator` starts the process in its own session and waits up to 120 seconds for the check to pass. The start, check and stop commands share a private persistent `TMPDIR` for that service. Start output goes to `~/.boatparty/state/<project>/services/<name>/output.log`. Use `boatparty service status emulator` for a fresh health check and `boatparty service down emulator` to stop it. Omit the name to act on all configured services. Pool and status show each member's last observed service health.

| Option | Default | One-line override |
| --- | --- | --- |
| Start during command preparation | `false` | `autostart = true` |
| Extend the idle deadline while healthy | `false` | `keep_awake = true` |
| Describe the service ports | `[]` | `ports = [5554]` |

**A healthy keep-awake service continues to consume billable VM time.** The local idle helper checks service health while this computer is online. Stop the service when you finish. For a foreground process tied to one client, use `boatparty serve`. To reach an existing helper, run `boatparty forward 5554 --local auto` and find its address with `boatparty url 5554`.

## Collect artifacts

Put screenshots and logs in an ignored directory. With a remote directory named `shots` and an existing local directory named `evidence`, the following command installs files under `evidence/shots`.

```bash
mkdir -p evidence
boatparty fetch --merge --move shots evidence/
```

Both flags default to off. Add `--merge` to replace matching files in a previous copy while retaining local-only files. Add `--move` to verify the downloaded archive and remove only unchanged regular files after local installation. New and modified files stay on the member for the next pull. Empty source directories stay in place. Move requires regular files and directories. An ordinary fetch follows symbolic links.
