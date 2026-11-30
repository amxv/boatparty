# Starts a helper in its own session, with no inherited runner descriptors.
manage_services() {
  python3 - "$state/state/$project/services" "$1" "$2" "${bp_services:-[]}" <<'PY_SERVICES'
import fcntl
import json
import os
from pathlib import Path
import subprocess
import sys
import time

base, action, name, config = sys.argv[1:]
services = [s for s in json.loads(config) if not name or s["name"] == name]
if name and not services:
    sys.exit(f"unknown service {name}")
def process_identity(pid):
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        if fields[0] != "Z":
            return [pid, fields[19], Path("/proc/sys/kernel/random/boot_id").read_text().strip()]
    except (OSError, IndexError, ValueError):
        pass
    return None


rows = []
for service in services:
    if action == "auto" and not service["autostart"]:
        continue
    root = Path(base) / service["name"]
    scratch = root / "tmp"
    scratch.mkdir(parents=True, exist_ok=True, mode=0o700)
    env = dict(os.environ, TMPDIR=str(scratch))
    def invoke(key, log):
        try:
            return subprocess.run(["bash", "-c", service[key]], env=env,
                                  stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                  timeout=10, check=False).returncode == 0
        except subprocess.TimeoutExpired:
            return False
    with (root / "lock").open("a") as lock, (root / "output.log").open("ab") as log:
        fcntl.flock(lock, fcntl.LOCK_EX)
        record = root / "process.json"
        try:
            previous = json.loads(record.read_text())
        except (OSError, ValueError):
            previous = None
        running = bool(previous and process_identity(previous[0]) == previous)
        ready = invoke("check", subprocess.DEVNULL)
        if action in ("auto", "up") and not ready:
            if not running:
                child = subprocess.Popen(["bash", "-c", service["start"]], env=env,
                                         start_new_session=True, stdin=subprocess.DEVNULL,
                                         stdout=log, stderr=log, close_fds=True)
                record.write_text(json.dumps(process_identity(child.pid)))
            deadline = time.monotonic() + 120
            while not invoke("check", subprocess.DEVNULL):
                if time.monotonic() >= deadline:
                    sys.exit(f'{service["name"]} failed readiness; see {log.name}')
                time.sleep(0.5)
            ready = True
        elif action == "down":
            if not invoke("stop", log) and (ready or running):
                sys.exit(f'{service["name"]} failed to stop; see {log.name}')
            ready = invoke("check", subprocess.DEVNULL)
            if ready:
                sys.exit(f'{service["name"]} is still ready after stop')
        try:
            previous = json.loads(record.read_text())
            running = bool(previous and process_identity(previous[0]) == previous)
        except (OSError, ValueError):
            running = False
        rows.append(dict(name=service["name"], ready=ready, running=ready or running, ports=service["ports"],
                         keep_awake=service["keep_awake"]))
print(json.dumps(rows))
PY_SERVICES
}
