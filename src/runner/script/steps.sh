
failed_step=""
preparing_sent=0

# Every subprocess in one step shares its deadline, including readiness checks.
step_shell() {
  local left=$((step_deadline - SECONDS))
  ((left > 0)) || { touch "$state/out/$nonce.timeout"; return 124; }
  python3 -c '
import os, signal, subprocess, sys
p = subprocess.Popen(["bash", "-c", sys.argv[2]], start_new_session=True)
def kill_session():
    # The whole session, including process groups of its own a step started.
    try:
        os.killpg(p.pid, signal.SIGKILL)
    except OSError:
        pass
    try:
        entries = os.listdir("/proc")
    except OSError:
        return
    for entry in entries:
        try:
            fields = open("/proc/" + entry + "/stat").read().rsplit(")", 1)[1].split()
            if int(fields[3]) == p.pid:
                os.kill(int(entry), signal.SIGKILL)
        except (OSError, ValueError, IndexError):
            pass
def terminate(signum, frame):
    kill_session()
    sys.exit(128 + signum)
for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
    signal.signal(sig, terminate)
try:
    rc = p.wait(timeout=int(sys.argv[1]))
except subprocess.TimeoutExpired:
    kill_session()
    p.wait()
    open(sys.argv[3], "w").close()
    rc = 124
sys.exit(rc if rc >= 0 else 128 - rc)
' "$left" "$1" "$state/out/$nonce.timeout"
}

step_begin() {
  step_limit="$1"
  step_deadline=$((SECONDS + step_limit))
}

step_in_time() {
  if [[ -f "$state/out/$nonce.timeout" ]]; then
    cleanup_files "$state/out/$nonce.timeout"
    failed_step="$1.$2"
    echo "boatparty: $failed_step timed out after ${step_limit}s" >&2
    return 124
  fi
}

# One step's shell line, in the current directory, output to stderr so the
# command's stdout stays its own.
run_step() {
  local section="$1" name="$2" why="$3" line="$4" rc=0 began=$SECONDS
  if [[ "$preparing_sent" == 0 && -n "${nonce:-}" ]]; then
    printf '\n%s!preparing\n' "$nonce" >&2
    preparing_sent=1
  fi
  echo "boatparty: $section $name ($why)" >&2
  # Without the lock's descriptor: a daemon a step starts must not hold it.
  step_shell "$line" </dev/null >&2 9>&- || rc=$?
  step_in_time "$section" "$name" || return $?
  if [[ "$rc" != 0 ]]; then
    echo "boatparty: $section step $name failed (exit $rc); the command did not run" >&2
    if [[ -n "$packages_broken" ]]; then
      echo "boatparty: note: the apt state is inconsistent ($packages_broken), which makes apt installs fail" >&2
    fi
    failed_step="$section.$name"
    return "$rc"
  fi
  echo "boatparty: $section $name done in $((SECONDS - began))s" >&2
}

# A check succeeds quietly.
check_passes() {
  [[ -n "$1" ]] && step_shell "$1" </dev/null >/dev/null 2>&1 9>&-
}

# Whether the system's package database reads whole. While boat restores a
# machine lazily, dpkg has read /var/lib/dpkg/status as empty (2026-12-04, on
# another project's sandbox): every package then looked missing, and the
# install that followed rewrote the database with only what it installed,
# which broke apt on that machine for good. coreutils is installed on every
# Debian and Ubuntu; a machine without dpkg has nothing to check.
package_database_whole() {
  command -v dpkg-query >/dev/null 2>&1 || return 0
  # shellcheck disable=SC2016 # dpkg's format, not the shell's
  [[ "$(dpkg-query -W -f='${Status}' coreutils 2>/dev/null)" == "install ok installed" ]]
}

# [[setup]] after every start of the machine: when this boot has not run the
# current setup steps yet, each runs unless its check succeeds. Never on a
# machine that is still restoring its files: the steps wait for the next
# command (the client waits for the restore before any command, so this is
# a guard).
run_setup() {
  local n=${#bp_setup_names[@]} i marker want why boot
  ((n)) || return 0
  boot="$(boot_id)"
  # A setup that saw the checkout served from the retired path runs again
  # once the checkout moves.
  export BOATPARTY_RETIRED_ROOT="${BOATPARTY_RUNNER_RETIRED_ROOT:-/var/lib/ascii-lazy/retired/}"
  export BOATPARTY_RESTARTED_FROM="${bp_restart_seconds:-}"
  export BOATPARTY_RETIRED_CHECKOUT=0
  case "$(cd "$repo" && pwd -P)/" in "$BOATPARTY_RETIRED_ROOT"*) BOATPARTY_RETIRED_CHECKOUT=1 ;; esac
  if [[ -d "${BOATPARTY_RETIRED_ROOT%/}/home/${repo#"$HOME"/}" ]]; then
    BOATPARTY_RETIRED_CHECKOUT=1
  fi
  local roots
  BOATPARTY_SYNC_INDEX="$(sync_index)"
  export BOATPARTY_SYNC_INDEX
  roots="$(output_roots)"
  export BOATPARTY_OUTPUT_ROOTS="$roots"
  marker="$state/setup/$project"
  want="$boot $(printf '%s\0' "${bp_setup_names[@]}" "${bp_setup_checks[@]}" "${bp_setup_runs[@]}" |
    git hash-object --stdin)"
  want="$want $BOATPARTY_RETIRED_CHECKOUT $BOATPARTY_RESTARTED_FROM"
  [[ -f "$marker" && "$(cat "$marker")" == "$want" ]] && return 0
  if is_hydrating || ! package_database_whole; then
    echo "boatparty: note: setup steps wait for the next command: the sandbox is still restoring its files" >&2
    return 0
  fi
  why="the sandbox started"
  if [[ -f "$marker" && "$(cut -d' ' -f1 "$marker")" == "$boot" ]]; then
    why="the setup steps changed"
  fi
  cd "$repo"
  for ((i = 0; i < n; i++)); do
    step_begin "${bp_setup_limits[$i]:-600}"
    check_passes "${bp_setup_checks[$i]}" && continue
    step_in_time setup "${bp_setup_names[$i]}" || return $?
    run_step setup "${bp_setup_names[$i]}" "$why" "${bp_setup_runs[$i]}" || return $?
    cd "$repo"
  done
  mkdir -p "$state/setup"
  printf '%s\n' "$want" >"$marker"
}

# The key of ensure step $1, in its directory: the step's own line, the
# content of its key files and the output of its key command.
ensure_key() {
  local i="$1" file
  {
    printf 'run %s\n' "${bp_ensure_runs[$i]}"
    while IFS= read -r file; do
      [[ -z "$file" ]] && continue
      if [[ -f "$file" ]]; then
        printf 'file %s %s\n' "$file" "$(git hash-object --no-filters -- "$file")"
      else
        printf 'file %s -\n' "$file"
      fi
    done <<<"${bp_ensure_keys[$i]}"
    if [[ -n "${bp_ensure_key_commands[$i]}" ]]; then
      printf 'command\n'
      step_shell "${bp_ensure_key_commands[$i]}" </dev/null 2>&1 9>&- || printf 'exit %s\n' "$?"
    fi
  } | git hash-object --stdin
}

# [[ensure]] before a command: a step runs when its key changed since it
# last succeeded, or when its check fails. A step whose directory does not
# exist is skipped. After its run the check must pass: a run that leaves it
# failing runs once more as a repair, and a repair that leaves it failing
# fails the step with the check's output, so a repair that changes nothing
# is reported instead of passing silently. A run sees
# BOATPARTY_ENSURE_REPAIR=1 when it runs because its check failed, 0
# otherwise.
run_ensure() {
  local n=${#bp_ensure_names[@]} i name dir key keyfile why rc repair out
  ((n)) || return 0
  mkdir -p "$state/ensure/$project"
  for ((i = 0; i < n; i++)); do
    step_begin "${bp_ensure_limits[$i]:-600}"
    name="${bp_ensure_names[$i]}"
    dir="$repo"
    [[ -n "${bp_ensure_dirs[$i]}" ]] && dir="$repo/${bp_ensure_dirs[$i]}"
    [[ -d "$dir" ]] || continue
    cd "$dir"
    if [[ -n "${bp_ensure_requires[$i]:-}" ]]; then
      local file matched=0
      while IFS= read -r file; do
        if [[ -f "$file" ]]; then matched=1; break; fi
      done <<<"${bp_ensure_requires[$i]}"
      [[ "$matched" == 1 ]] || continue
    fi
    key="$(ensure_key "$i")"
    step_in_time ensure "$name" || return $?
    keyfile="$state/ensure/$project/$name"
    why=""
    if [[ ! -f "$keyfile" ]]; then
      if check_passes "${bp_ensure_checks[$i]}"; then
        printf '%s\n' "$key" >"$keyfile"
        continue
      fi
      why="first run"
    elif [[ "$(cat "$keyfile")" != "$key" ]]; then
      why="its key changed"
    elif [[ -n "${bp_ensure_checks[$i]}" ]] && ! check_passes "${bp_ensure_checks[$i]}"; then
      why="its check failed"
    fi
    step_in_time ensure "$name" || return $?
    if [[ -n "$why" ]]; then
      repair=0
      if [[ "$why" == "its check failed" ]]; then repair=1; fi
      while :; do
        rc=0
        export BOATPARTY_ENSURE_REPAIR="$repair"
        run_step ensure "$name" "$why" "${bp_ensure_runs[$i]}" || rc=$?
        unset BOATPARTY_ENSURE_REPAIR
        if [[ "$rc" != 0 ]]; then
          cd "$repo"
          return "$rc"
        fi
        cd "$dir"
        [[ -n "${bp_ensure_checks[$i]}" ]] || break
        if out="$(step_shell "${bp_ensure_checks[$i]}" </dev/null 2>&1 9>&-)"; then break; fi
        step_in_time ensure "$name" || return $?
        if [[ "$repair" == 1 ]]; then
          if [[ -n "$out" ]]; then printf '%s\n' "$out" >&2; fi
          echo "boatparty: ensure step $name ran, but its check still fails; the command did not run" >&2
          failed_step="ensure.$name"
          cd "$repo"
          return 1
        fi
        repair=1
        why="its check failed after the run"
      done
      # Keyed on what is there now, so a step that rewrites a key file
      # settles instead of running again next time.
      key="$(ensure_key "$i")"
      step_in_time ensure "$name" || return $?
      printf '%s\n' "$key" >"$keyfile"
    fi
  done
  cd "$repo"
}

# Everything that prepares the checkout for a command, under the checkout
# lock so overlapping commands do not install at once.
prepare_command() {
  local rc=0
  lock_checkout
  give_back_files || true
  heal_caches || echo "boatparty: checking the build caches failed" >&2
  check_packages || echo "boatparty: checking the apt state failed" >&2
  run_setup || rc=$?
  if [[ "$rc" == 0 ]]; then run_ensure || rc=$?; fi
  if [[ "$rc" == 0 && -n "${bp_services:-}" && "$mode" != attached-run ]]; then
    manage_services auto "" >/dev/null || { rc=$?; failed_step=service; }
  fi
  unlock_checkout
  cd "$repo"
  return "$rc"
}

