
# ---------------------------------------------------------------------------
# The system's package state after each start of the machine. boat can
# restore a stopped sandbox onto a new machine with a package database that
# contradicts itself: on 2026-12-14 sandboxes of two projects came back with
# dbus-bin, dbus-daemon and libdbus-1-3 at one version and dbus-x11, which
# requires exactly that version, still listed at the one before. apt-get
# check failed, and so did every apt install after it, which surfaced only
# as the failure of the first step that installed something.
#
# Once per boot, before the first command and never while the machine is
# still restoring, the runner asks dpkg whether it left packages
# unconfigured and apt whether any dependency is unmet. When something is
# wrong it names the packages and, as root or with passwordless sudo,
# repairs it the way apt suggests and nothing more: dpkg --configure -a for
# packages dpkg left unconfigured, then apt-get -f install with --no-remove
# (it never removes a package), refreshing the package lists once when the
# versions it needs are not in them. The run carries the event
# "apt-repaired <packages>", or "apt-inconsistent <packages>" while the
# state is still broken; a broken state is checked and reported again
# before every command of that boot, but repaired only once. A machine
# without dpkg and apt has nothing to check. BOATPARTY_RUNNER_PACKAGES=0
# skips the check (in tests, the machine they run on is not the one under
# test).

# The packages a broken state involves, while it is known to be broken, so a
# failing step can name the likely cause.
packages_broken=""
# What the last packages_inconsistent found: the packages, space-separated,
# and what dpkg and apt said.
packages_found=""
packages_report=""

# A command as root: directly when the runner is root, else through
# passwordless sudo. Exit 126 without running it when neither works.
as_root() {
  if [[ "$(id -u)" == 0 ]]; then
    "$@"
  elif command -v sudo >/dev/null 2>&1 && sudo -n true 2>/dev/null; then
    sudo -n "$@"
  else
    return 126
  fi
}

# Whether dpkg left packages unconfigured or apt sees an unmet dependency.
# apt checks without its lock, so an install running elsewhere cannot make
# the check fail; as root it also saves the cache it builds, which makes the
# next check quicker.
packages_inconsistent() {
  local audit check rc=0
  audit="$(dpkg --audit 2>&1)" || true
  check="$(as_root apt-get check -q -o Debug::NoLocking=1 2>&1 </dev/null)" || rc=$?
  if [[ "$rc" == 126 ]]; then
    rc=0
    check="$(apt-get check -q -o Debug::NoLocking=1 2>&1 </dev/null)" || rc=$?
  fi
  if [[ -z "$audit" && "$rc" == 0 ]]; then return 1; fi
  # dpkg lists each package indented under a heading, apt as " name : ".
  packages_found="$(
    {
      printf '%s\n' "$audit" | awk '/^ [^ ]/ { print $1 }'
      printf '%s\n' "$check" | awk '/^ [^ ]+ : / { print $1 }'
    } | awk 'NF && !seen[$0]++' | tr '\n' ' '
  )"
  packages_found="${packages_found% }"
  packages_report="$(
    {
      printf '%s\n' "$audit" | awk 'NF'
      printf '%s\n' "$check" | grep -E '^( |E: )' || true
    } | head -n 20
  )"
  return 0
}

# One repair command as root, bounded in time, its output in the log. No
# lock descriptor reaches it: a service a package script restarts must not
# hold the runner's locks.
repair_packages_with() {
  local limit=()
  if command -v timeout >/dev/null 2>&1; then limit=(timeout 600); fi
  as_root ${limit[@]+"${limit[@]}"} env DEBIAN_FRONTEND=noninteractive "$@" \
    </dev/null >>"$state/packages.log" 2>&1 4>&- 5>&- 6>&- 8>&- 9>&-
}

# The repair apt suggests, never removing a package. Succeeds when the state
# is consistent afterwards.
repair_packages() {
  local fix=(apt-get -f install -y -q --no-remove -o DPkg::Lock::Timeout=120
    -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold)
  : >"$state/packages.log"
  if [[ -n "$(dpkg --audit 2>/dev/null)" ]]; then
    repair_packages_with dpkg --configure -a --force-confdef --force-confold || true
  fi
  packages_inconsistent || return 0
  repair_packages_with "${fix[@]}" || true
  packages_inconsistent || return 0
  # The versions apt needs may be newer than the package lists it has.
  repair_packages_with apt-get update -q || true
  repair_packages_with "${fix[@]}" || true
  ! packages_inconsistent
}

# Lines on stderr, each prefixed like boatparty's own messages.
report_lines() {
  local line
  while IFS= read -r line; do
    if [[ -n "$line" ]]; then echo "boatparty:   ${line# }" >&2; fi
  done
}

packages_event() {
  if [[ -n "${nonce:-}" ]]; then
    printf '\n%s!%s%s\n' "$nonce" "$1" "${packages_found:+ $packages_found}" >&2
  fi
}

# Before the first command of each boot: see the comment at the top of this
# part. The marker holds "<boot> ok" once the state was consistent, or
# "<boot> repaired" once a repair was tried.
check_packages() {
  local marker="$state/packages" boot seen="" began=$SECONDS rc=0 repaired
  [[ "${BOATPARTY_RUNNER_PACKAGES:-}" != 0 ]] || return 0
  command -v dpkg >/dev/null 2>&1 && command -v apt-get >/dev/null 2>&1 || return 0
  boot="$(boot_id)"
  if [[ -f "$marker" ]]; then seen="$(cat "$marker")"; fi
  [[ "$seen" == "$boot ok" ]] && return 0
  # Mid-restore the package database can read empty; the next command checks.
  is_hydrating && return 0
  package_database_whole || return 0
  packages_found=""
  packages_report=""
  if ! packages_inconsistent; then
    printf '%s ok\n' "$boot" >"$marker"
    return 0
  fi
  packages_broken="${packages_found:-apt-get check fails}"
  if [[ "$seen" == "$boot repaired" ]]; then
    echo "boatparty: apt state still inconsistent: $packages_broken (sudo apt-get -f install repairs it; the last attempt's output is in $state/packages.log)" >&2
    packages_event apt-inconsistent
    return 0
  fi
  echo "boatparty: apt state inconsistent after the machine started: $packages_broken" >&2
  report_lines <<<"$packages_report"
  printf '%s repaired\n' "$boot" >"$marker"
  as_root true || rc=$?
  if [[ "$rc" == 126 ]]; then
    echo "boatparty: repairing it needs root: run sudo apt-get -f install" >&2
    packages_event apt-inconsistent
    return 0
  fi
  echo "boatparty: repairing it with apt-get -f install --no-remove" >&2
  repaired="$packages_broken"
  if repair_packages; then
    packages_broken=""
    packages_found="$repaired"
    printf '%s ok\n' "$boot" >"$marker"
    echo "boatparty: repaired the apt state in $((SECONDS - began))s: $repaired" >&2
    packages_event apt-repaired
    return 0
  fi
  packages_broken="${packages_found:-apt-get check fails}"
  tail -n 10 "$state/packages.log" | report_lines
  echo "boatparty: apt state still inconsistent after the repair: $packages_broken; apt installs fail until it is repaired (the repair's output is in $state/packages.log)" >&2
  packages_event apt-inconsistent
}
