# Aggregate ticks across all CPUs. Linux already includes guest time in user/nice.
cpu_ticks() {
  local tag user nice system idle iowait irq softirq steal rest
  local file="${BOATPARTY_RUNNER_PROC_STAT:-/proc/stat}"
  [[ -r "$file" ]] && read -r tag user nice system idle iowait irq softirq steal rest <"$file" &&
    [[ "$tag" == cpu && "$steal" =~ ^[0-9]+$ ]] || return 1
  cpu_total=$((user + nice + system + idle + iowait + irq + softirq + steal))
  cpu_steal="$steal"
}

# Sample sandbox-wide memory use, including processes that outlive one command.
# A child of the supervisor exits on orphaning. Only new highs touch the file.
sample_memory() {
  exec perl -e '
    my ($path, $owner) = @ARGV;
    my $peak = -1;
    while (getppid() == $owner && open(my $mem, "<", "/proc/meminfo")) {
      my %kb;
      while (<$mem>) { $kb{$1} = $2 if /^(MemTotal|MemAvailable):\s+(\d+)/ }
      last unless defined $kb{MemAvailable};
      my $used = $kb{MemTotal} - $kb{MemAvailable};
      if ($used > $peak) {
        $peak = $used;
        open(my $f, ">", "$path.tmp") or last;
        print $f ($peak * 1024), " ", ($kb{MemTotal} * 1024);
        close $f; rename "$path.tmp", $path;
      }
      sleep 1;
    }' "$1" "$2"
}

# Signal the command's whole session (see session_pl): TERM, then KILL for
# whatever is still there a few seconds later.
kill_session() {
  local pid="$1" signalled=0 _
  # Before setsid the forked shell can take TERM and still exec the
  # launcher. Keep looking for the session while that leader is alive.
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    if [[ "$signalled" == 1 ]]; then
      signal_session 0 "$pid" || return 0
    elif signal_session TERM "$pid"; then
      signalled=1
    elif ! kill -TERM "$pid" 2>/dev/null && ! signal_session 0 "$pid"; then
      # Neither the leader nor a session it left behind still exists.
      return 0
    fi
    sleep 0.5
  done
  if [[ "$signalled" == 0 ]]; then kill -KILL "$pid" 2>/dev/null || true; fi
  signal_session KILL "$pid" || true
}

# Each command's RAM TMPDIR is <shm>/boatparty-<nonce>, and <dir>.owner holds
# its runner's pid until the command ends. Only the command gets the folder
# as TMPDIR (not this runner, its sampler or its watchers), so a live process
# whose environment still names it after the command ended is one the
# command left running: a daemon it started with setsid, or a background job
# it did not wait for. Such a process keeps its folder; a later command
# removes it once nothing uses it. Only Linux shows other processes'
# environments; elsewhere a folder counts as unused.
run_tmp_in_use() {
  [[ -r /proc/self/environ ]] || return 1
  # This runner's environment has no TMPDIR=<dir>, nor has grep's.
  grep -qsxzF -- "TMPDIR=$1" /proc/[0-9]*/environ
}

# At the end of a command: its folder goes unless a process it left uses it.
release_run_tmp() {
  cleanup_files "$1.owner"
  run_tmp_in_use "$1" && return 0
  cleanup_tree "$1" "command scratch"
}

# Remove earlier commands' folders that nothing uses any more: their runner
# is gone and no live process was started with them as TMPDIR.
sweep_run_tmps() {
  local dir owner
  for dir in "$1"/boatparty-*; do
    [[ -d "$dir" && ! -L "$dir" ]] || continue
    owner="$(cat "$dir.owner" 2>/dev/null || true)"
    if [[ "$owner" =~ ^[0-9]+$ ]] && kill -0 "$owner" 2>/dev/null; then continue; fi
    run_tmp_in_use "$dir" && continue
    cleanup_tree "$dir" "stale scratch" 2>/dev/null
    cleanup_files "$dir.owner"
  done
}

# Writes the command's changes to the checkout as a patch against the latest
# sync, under the checkout lock, then prints the trailer. A cancelled command
# sends nothing back. The trailer is always printed, even when the
# bookkeeping fails, so the command's exit code is never lost.
#
# After a command that ran, build outputs are floored; directory mtimes are
# recorded either way. Both are best-effort.
finish() {
  local nonce="$1" rc="$2" wip="$3" ran="${4:-1}" idx base after="-" bytes=0 patch
  patch="$state/out/$nonce.patch"
  lock_checkout
  idx="$(sync_index)"
  cd "$repo"
  # Compare with the latest sync, not this command's: if another command
  # re-synced the checkout meanwhile, those edits are not this command's
  # changes and must not come back as a patch.
  if base="$(git rev-parse -q --verify refs/boatparty/wip)"; then
    if [[ "$base" != "$wip" ]]; then
      echo "boatparty: note: the checkout was re-synced while this command ran; its result may mix old and new files" >&2
    fi
    if stage_all "$idx" && after="$(GIT_INDEX_FILE="$idx" git write-tree)"; then
      if [[ ! -e "$state/out/$nonce.cancelled" && "$after" != "$(git rev-parse "$base^{tree}")" ]]; then
        if git diff --binary --full-index "$base" "$after" >"$patch"; then
          bytes="$(wc -c <"$patch" | tr -d ' ')"
        else
          cleanup_files "$patch"
          echo "boatparty: could not record the command's file changes" >&2
        fi
      fi
    else
      after="-"
      echo "boatparty: could not stage the command's file changes" >&2
    fi
  fi
  if [[ "$mode" == gate ]]; then
    # The gate lease is exclusive. Restore tracked and untracked changes,
    # keeping ignored build outputs warm between checks.
    apply_snapshot "$wip" "$wip" "" ""
  fi
  if [[ "$ran" == 1 ]]; then
    floor_mtimes || echo "boatparty: flooring build output mtimes failed" >&2
  fi
  save_dir_mtimes || echo "boatparty: recording directory mtimes failed" >&2
  unlock_checkout
  cleanup_files "$state/out/$nonce.cancelled"
  trailer "$nonce" "$rc" "$after" "$bytes" "${cpu_percent:--} ${resources:-}"
}

# attached-run / supervise <nonce> <pack: 0|1|@name> <wip> <head> <branch or ""> <refs: send|keep> <history: head|full> <spec> <command>
#
# stdin starts with the build credentials block ("git-name <name>",
# "git-email <email>", "github-token <token>", each optional, then an empty
# line), followed by what `sync` reads.
#
# Syncs like `sync`; applies the credentials (see "Build credentials") for
# the steps and the command; exports [run.env] and BOATPARTY=1; runs the setup steps
# (first command after a start) and the ensure steps, announcing them with
# the event "preparing"; then runs the shell line in the checkout in a
# session of its own with stdin detached and a private RAM TMPDIR (kept for
# processes the command leaves running; see run_tmp_in_use), and diffs
# what it changed. A failing step ends the invocation with the step's exit
# code and the event "failed-step <section>.<name>"; the command does not
# run.
#
# In attached-run and serve, stdin stays open for as long as the client wants the command: end of file
# (the client closed it, or the client died and its SSH channel closed)
# terminates the command's session. On a shared SSH master that is the
# only sign of a dead client; the session itself survives it.
#
# serve <nonce> ... <command> <ready-port or ->: the same for a server (see
# "Servers"): it is marked as serving while it runs, and with a ready port the
# event "ready" follows once that port listens.
mode_run() {
  local nonce="$1" wip="$3" command="$9" ready_port="${10:--}" rc=0 pid watcher ready=""
  local shm run_tmp="" tmp_env=()
  if [[ "$serve_mode" == 1 && "$ready_port" != - && ! "$ready_port" =~ ^[0-9]+$ ]]; then
    echo "boatparty runner: bad ready port $ready_port" >&2
    exit 2
  fi
  load_spec "$8"
  trap stop_token EXIT
  read_credentials
  # A server may outlive a day; its marker stays while it runs.
  find "$state/out" -maxdepth 1 -type f ! -name '*.serve' ! -name '*.desktop' ! -name '*.owner' -mmin +1440 -delete 2>/dev/null || true
  if [[ "$serve_mode" == 1 ]]; then reap_servers "$ready_port"; fi
  prune_serve_markers
  cache_in_use
  if [[ "$mode" != supervise ]]; then receive "$1" "$2" "$3" "$4" "$5" "$6" "$7"; fi
  if [[ "$mode" != supervise ]]; then printf '\n%s!synced\n' "$nonce" >&2; fi
  cd "$repo"
  apply_identity
  apply_env
  if [[ "$serve_mode" == 1 && "${11:-}" == desktop ]]; then
    desktop_start "$nonce"
    trap 'stop_token; cleanup_files "$state/out/$nonce.desktop"; desktop_idle' EXIT
    desktop_env
    if [[ "$ready_port" == - ]]; then ready_port=window; fi
  else
    desktop_idle
  fi
  serve_token
  prepare_command || rc=$?
  if [[ "$rc" != 0 ]]; then
    stop_token
    printf '\n%s!failed-step %s\n' "$nonce" "${failed_step:-unknown}" >&2
    finish "$nonce" "$rc" "$wip" 0
    exit "$rc"
  fi
  if [[ "$CHECKOUT_CHANGED" == 1 ]] && floor_on; then wait_next_second; fi
  # Restored machines pay a lot per fsync, which makes scratch-heavy tests
  # slow; a private RAM TMPDIR keeps scratch I/O off the disk. The command
  # alone gets it (see run_tmp_in_use).
  shm="${BOATPARTY_RUNNER_SHM:-/dev/shm}"
  if [[ "$bp_ram_tmp" == 1 && -d "$shm" && -w "$shm" ]]; then
    sweep_run_tmps "$shm"
    run_tmp="$shm/boatparty-$nonce"
    printf '%s\n' "$$" >"$run_tmp.owner"
    mkdir -m 700 "$run_tmp" 2>/dev/null || mkdir -p "$run_tmp"
    tmp_env=(env "TMPDIR=$run_tmp")
  fi
  # SSH sessions default to a soft limit of 1024 open files, which makes
  # file-heavy test suites fail with EMFILE.
  ulimit -n "$(ulimit -Hn)" 2>/dev/null || true
  if [[ "$serve_mode" == 1 ]]; then
    printf '%s\n' "$$" >"$state/out/$nonce.owner"
    export BOATPARTY_SERVER_SESSION="$nonce"
  fi
  local cpu_total=0 cpu_steal=0 cpu_percent=""
  cpu_ticks || true
  local start_total="$cpu_total" start_steal="$cpu_steal"
  exec 8<&0
  printf '\n%s!started\n' "$nonce" >&2
  # A session of its own, so a cancel can signal the whole session (under
  # supervise, the session the detached supervisor made for this runner).
  if [[ "$mode" == supervise ]]; then
    ${tmp_env[@]+"${tmp_env[@]}"} bash -c "$command" </dev/null 8<&- 5>&- &
  else
    perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' ${tmp_env[@]+"${tmp_env[@]}"} bash -c "$command" </dev/null 8<&- 5>&- &
  fi
  pid=$!
  printf '%s\n' "$pid" >"$state/out/$nonce.pid"
  if [[ "$serve_mode" == 1 ]]; then
    printf '%s\n' "$pid" >"$state/out/$nonce.serve"
    if [[ "$ready_port" != - ]]; then
      watch_ready "$nonce" "$ready_port" "$pid" </dev/null >/dev/null 8<&- &
      ready=$!
    fi
  fi
  if [[ "$mode" != supervise ]]; then
    (
      # Read until end of file; nothing is sent after the pack.
      while IFS= read -r -d '' ignored <&8; do :; done
      : >"$state/out/$nonce.cancelled"
      kill_session "$pid"
    ) </dev/null >/dev/null 2>&1 &
    watcher=$!
  fi
  exec 8<&-
  # Quietly: bash would report a job killed by a signal on stderr.
  local sample="$state/out/$nonce.memory" sampler peak=- total=- delta=- disk=- floor=-
  local owner_pid
  owner_pid="$(exec perl -e 'print getppid()')"
  sample_memory "$sample" "$owner_pid" </dev/null >/dev/null 2>&1 5>&- &
  sampler=$!
  { wait "$pid"; } 2>/dev/null || rc=$?
  printf '\n%s!exited %s\n' "$nonce" "$rc" >&2
  # A short command can finish during the sampler subshell's startup, when
  # TERM can be lost. No graceful shutdown is needed: samples use rename.
  kill -KILL "$sampler" 2>/dev/null || true
  wait "$sampler" 2>/dev/null || true
  if [[ -s "$sample" ]]; then
    read -r peak total <"$sample" || true
  elif [[ -r /proc/meminfo ]]; then
    read -r peak total < <(awk '/^MemTotal:/ {t=$2} /^MemAvailable:/ {a=$2} END {if (a && t) printf "%.0f %.0f\n",(t-a)*1024,t*1024}' /proc/meminfo) || true
  fi
  cleanup_files "$sample" "$sample.tmp"
  if cpu_ticks && ((start_total > 0 && cpu_total > start_total && cpu_steal >= start_steal)); then
    cpu_percent=$((100 * (cpu_steal - start_steal) / (cpu_total - start_total)))
  fi
  if [[ "$mode" != supervise ]]; then
    if [[ ! -e "$state/out/$nonce.cancelled" ]]; then kill -KILL "$watcher" 2>/dev/null || true; fi
    # During cancellation the watcher finishes TERM/KILL escalation.
    wait "$watcher" 2>/dev/null || true
  fi
  if [[ -n "$ready" ]]; then
    kill -KILL "$ready" 2>/dev/null || true
    wait "$ready" 2>/dev/null || true
  fi
  stop_token
  cleanup_files "$state/out/$nonce.pid" "$state/out/$nonce.serve" "$state/out/$nonce.owner"
  if [[ -n "$run_tmp" ]]; then release_run_tmp "$run_tmp"; fi
  exec 5>&-
  trim_caches || echo "boatparty: cache pruning failed" >&2
  local oom boot prev_boot prev_count
  oom="$(awk '$1=="oom_kill" {print $2}' /proc/vmstat 2>/dev/null)" || true
  boot="$(boot_id)" || true
  if [[ "$oom" =~ ^[0-9]+$ && -n "$boot" ]]; then
    if [[ -f "$state/oom-count" ]] && read -r prev_boot prev_count <"$state/oom-count" &&
        [[ "$prev_boot" == "$boot" && "$prev_count" =~ ^[0-9]+$ ]] && ((oom >= prev_count)); then
      delta=$((oom - prev_count))
    fi
    (echo "$boot $oom" >"$state/out/$nonce.oom" && mv "$state/out/$nonce.oom" "$state/oom-count") || true
  fi
  read -r disk floor < <(df -Pk . | awk -v floor="$bp_min_free_gb" 'END {cap=$2*1024/5; printf "%.0f %.0f\n",$4*1024,(floor=="auto" ? (cap<25e9 ? cap : 25e9) : floor*1e9)}') || true
  if ((! ${#bp_cache_dirs[@]} || ! ${#bp_output_dirs[@]})); then floor=-; fi
  resources="${peak:--} ${total:--} $delta ${disk:--} ${floor:--}"
  finish "$nonce" "$rc" "$wip" 1
  maybe_maintain || true
  exit "$rc"
}

# fetch-patch <nonce> [discard]: print the patch a run left, then delete
# it. With "discard" (the client downloaded it another way), only delete it.
mode_fetch_patch() {
  local file="$state/out/$1.patch"
  if [[ "${2:-}" != discard ]]; then cat "$file"; fi
  rm -f "$file"
}

# kill <nonce>: terminate a running command's session.
mode_kill() {
  local pid
  pid="$(cat "$state/out/$1.pid" 2>/dev/null || true)"
  if [[ -n "$pid" ]]; then kill_session "$pid"; fi
}

# settle <spec>: the last step on a builder before its disk is saved as a
# base. Floors every build output (not only those changed since the last
# pass), records directory mtimes, drops this tool's per-invocation scratch
# (out/, in/), packs the repository's reachable objects into one pack, and
# flushes the filesystem, so the stop that follows captures a quiet disk.
# Prints "settled".
mode_settle() {
  load_spec "${1:--}"
  lock_checkout
  rm -f "$state/floor/$project.stamp"
  floor_mtimes || echo "boatparty: flooring build output mtimes failed" >&2
  save_dir_mtimes || echo "boatparty: recording directory mtimes failed" >&2
  find "$state/out" "$state/in" -mindepth 1 -maxdepth 1 -exec rm -rf {} + 2>/dev/null || true
  if [[ -d "$repo/.git" ]]; then
    # After any background `maintain` (its lock), never beside it.
    exec 6>"$state/maintain.lock"
    if command -v flock >/dev/null 2>&1; then flock 6; fi
    git -C "$repo" repack -a -d -q 2>/dev/null || echo "boatparty: packing the repository failed" >&2
    exec 6>&-
  fi
  unlock_checkout
  sync
  wait_next_second
  echo settled
}

# A run's detached supervisor can outlive a killed client. Keep its checkout
# protected until it exits, even after the client's member checkout lock is gone.
case "$mode" in
  run|sync|serve|seed)
    exec 4>"$state/run.lock"
    perl -e 'unless (flock(STDIN, 2|4)) {
      print STDERR "boatparty: waiting for a previous run on the sandbox\n";
      flock(STDIN, 2) or die "cannot lock sandbox run: $!"
    }' <&4
    # The local member checkout lock serializes attached clients. Only detached
    # runs need ownership past this point.
    if [[ "$mode" != run ]]; then exec 4>&-; fi
    ;;
esac

case "$mode" in
  sync) mode_sync "$@" ;;
  run) mode_detach "$@" ;;
  attached-run) mode_run "$@" ;;
  supervise) CHECKOUT_CHANGED="$BOATPARTY_CHECKOUT_CHANGED"; unset BOATPARTY_CHECKOUT_CHANGED; mode_run "$@" ;;
  reattach) stream_job "$@" ;;
  cancel-run) run_directory "$1"; [[ ! -d "$job" ]] || touch "$job/cancel" ;;
  gate)
    # A killed client can lose its local lease a little before its runner
    # finishes cancelling. Hold this lock through patch capture and reset.
    exec 5>"$state/gate.lock"
    if command -v flock >/dev/null 2>&1 && ! flock -n 5; then exit 95; fi
    (exec 5>&-; mode_run "$@")
    ;;
  serve)
    serve_mode=1
    mode_run "$@"
    ;;
  service) load_spec "$1"; mkdir -p "$repo"; cd "$repo"; apply_env; manage_services "$2" "${3:-}" ;;
  pipe) mode_pipe "$@" ;;
  seed) mode_seed "$@" ;;
  credential) mode_credential "$@" ;;
  hold) mode_hold "$@" ;;
  shell) mode_board "$@" ;;
  maintain) mode_maintain ;;
  fetch-patch) mode_fetch_patch "$@" ;;
  kill) mode_kill "$@" ;;
  desktop) desktop_start request ;;
  settle) mode_settle "$@" ;;
  *)
    echo "boatparty runner: unknown mode $mode" >&2
    exit 2
    ;;
esac
