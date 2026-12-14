#!/usr/bin/env bash
# The boatparty runner: the remote half of boatparty.
#
# The client embeds this file, uploads it to the sandbox as
# /home/user/.boatparty/bin/runner-<content-hash>.sh and runs it by path, so
# the sandbox always runs the matching version and no process command line
# carries the script text.
#
# Invocation: bash runner-<hash>.sh <mode> <project> <args...>
# Modes: sync, run, gate (attached run on a commit, reset after diff), serve (a long-running `run`; see "Servers"), pipe (a
# command fed the caller's input; see "Piped input"), seed, fetch-patch,
# desktop (starts streaming and pins it this boot), kill, maintain, settle (a builder's last step before its base is saved),
# credential (Git's credential helper inside a command; see "Build
# credentials"), hold and shell (`boatparty shell`'s shell or command with
# the credentials and [run.env]; see "Credentials for `boatparty shell`").
#
# The repository keeps this script as parts (src/runner/script/*.sh) that
# the binary joins in a fixed order; only the joined text is uploaded.
#
# sync and run name a RunnerSpec: the project's resolved settings, written by
# the client to /home/user/.boatparty/specs/<hash>.sh (also named by content
# hash) and sourced here. A spec file that is missing is reported like a
# missing runner (exit 96), so the client uploads both and retries. "-"
# names no spec: nothing is applied. The spec only holds data (shell arrays);
# every workaround below is either driven by it or stack-neutral.
#
# A gate that still has a remote owner exits 95 before receiving its pack.
# Results travel on stderr as frames keyed by a per-invocation nonce:
#   event:                "\n<nonce>!<event>\n" (run and pipe emit "started";
#                         serve also "ready"; "exited <code>" starts the
#                         deadline for reporting the result after cleanup)
#   trailer, always last: "\n<nonce> <exit-code> <resulting-tree> <patch-bytes> [<cpu-steal-percent> <peak-bytes> <total-bytes> <oom-delta> <free-bytes> <floor-bytes>] ("-" means unavailable)\n"
#   or, with exit 97:     "\n<nonce> needfull\n"
# In attached modes everything else on stderr and all stdout pass through.
# run syncs first, emits !armed, and reads "go" before starting supervise in
# a new session. The worker runs preparation, the command and finish. run
# and reattach <nonce> <out-offset> <err-offset> stream two captured files
# on stdout as frames (u8 kind, u32 big-endian length, payload). Kinds 0
# and 1 carry stdout and raw stderr including the above events/trailer. Kind
# 3 confirms attachment. Kind 2 ends both streams after the final byte.
# A client commits offsets after whole frames, preserves the stderr frame
# parser between connections, renews the lease with H, and cancels with C
# (or cancel-run <nonce>). EOF detaches. After 10 minutes without renewal
# the supervisor stops the command's session. Exit 98 means this job cannot be recovered.
# attached-run (builder), serve and pipe retain their stdin EOF watchers.
#
# Tests run this script locally: BOATPARTY_RUNNER_REPO and
# BOATPARTY_RUNNER_STATE replace the checkout and state directories;
# BOATPARTY_RUNNER_SHM (the RAM directory), BOATPARTY_RUNNER_BOOT_ID and
# BOATPARTY_RUNNER_HYDRATING (1 or 0) and BOATPARTY_RUNNER_HOME (the home
# directory whose root-owned files go back to the user) stand in for the
# machine's; BOATPARTY_RUNNER_PACKAGES=0 skips the check of the machine's
# apt state (see "package state").
#
# History: in "head" mode the client sends HEAD's commit and complete tree
# but none of its parents, and the checkout records HEAD as a shallow
# boundary (.git/shallow), so `git log` shows one commit and integrity checks
# find nothing missing. Old boundaries stay listed, because reflogs still
# name those commits. "full" mode drops every boundary whose parents have
# arrived, which deepens a checkout that was synced in "head" mode before.
#
# Keep it compatible with bash 3.2 (macOS /bin/bash), which runs the tests.
set -euo pipefail

mode="${1:-}"
project="${2:-}"
if [[ -z "$mode" || -z "$project" ]]; then
  echo "boatparty runner: usage: runner.sh <mode> <project> <args...>" >&2
  exit 2
fi
shift 2

# The checkout: /home/user/<project>, or the project's [sandbox] remote_path,
# which the client passes as BOATPARTY_RUNNER_REPO. Not passed on to
# commands; a detached `maintain` gets it explicitly.
repo="${BOATPARTY_RUNNER_REPO:-/home/user/$project}"
unset BOATPARTY_RUNNER_REPO
state="${BOATPARTY_RUNNER_STATE:-/home/user/.boatparty}"
mkdir -p "$state/out" "$state/in"

# The private index the checkout is staged into, so the real index is free to
# match HEAD.
sync_index() { printf '%s/.git/boatparty-index' "$repo"; }

# A build can create and delete files while the private index is refreshed;
# git then fails on a path that vanished. Retry briefly.
stage_all() {
  local idx="$1" _
  for _ in 1 2 3 4 5; do
    GIT_INDEX_FILE="$idx" git add -A 2>/dev/null && return 0
    sleep 0.2
  done
  GIT_INDEX_FILE="$idx" git add -A
}

# Commands for one workspace may overlap, so every step that touches the
# private index or moves the checkout holds this lock.
lock_checkout() {
  exec 9>"$state/checkout.lock"
  if command -v flock >/dev/null 2>&1; then
    flock 9
  else
    # macOS has flock(2) but no flock command. This duplicate of fd 9
    # owns the same open file description, so the lock survives Perl's exit.
    perl -e 'flock(STDIN, 2) or die "cannot lock checkout: $!"' <&9
  fi
}
# Never let a failed cleanup replace a command's exit status or flood stderr.
cleanup_files() {
  rm -f -- "$@" 2>/dev/null || echo "boatparty: could not remove command bookkeeping" >&2
}

cleanup_tree() {
  local flag=--one-file-system
  [[ "$OSTYPE" != darwin* ]] || flag=-x
  if command -v mountpoint >/dev/null 2>&1 && mountpoint -q -- "$1"; then
    echo "boatparty: could not remove $2" >&2
    return 0
  fi
  rm -rf "$flag" -- "$1" 2>/dev/null || echo "boatparty: could not remove $2" >&2
}

unlock_checkout() { exec 9>&-; }

# Perl that signals a command's whole session: every process whose session
# or process group is the command's leader pid, including process groups of
# their own that the command started (an app's sidecars, a shell with job
# control). A process that calls setsid leaves the session on purpose, as a
# daemon does, and is left alone. Linux names sessions in /proc; without it
# (macOS, where the tests also run) only the process group is signalled.
# signal_session(signal, leader) is true while such a process exists; signal
# 0 only looks. It never signals its own session.
# shellcheck disable=SC2016 # Perl, expanded by perl
session_pl='
sub signal_session {
  my ($signal, $sid) = @_;
  return 0 unless $sid =~ /^[0-9]+$/ && $sid > 1;
  my @pids;
  if (opendir(my $proc, "/proc") && -r "/proc/self/stat") {
    my $own = "";
    if (open(my $self, "<", "/proc/self/stat")) { (my $line = <$self>) =~ /^.*\)\s+\S+\s+\d+\s+\d+\s+(\d+)/; $own = $1 // "" }
    return 0 if $own eq $sid;
    for my $pid (grep { /^[0-9]+$/ } readdir $proc) {
      open(my $stat, "<", "/proc/$pid/stat") or next;
      my $line = <$stat>;
      next unless defined $line && $line =~ /^.*\)\s+(\S+)\s+\d+\s+(\d+)\s+(\d+)/;
      push @pids, $pid if $1 ne "Z" && $pid != $$ && ($2 == $sid || $3 == $sid);
    }
    kill($signal, @pids) if @pids && $signal ne "0";
    return scalar @pids;
  }
  return kill($signal, -$sid);
}
'

# signal_session <signal> <leader>: see session_pl.
signal_session() {
  perl -e "$session_pl"' exit(signal_session(@ARGV) ? 0 : 1)' "$1" "$2"
}

needfull() {
  printf '\n%s needfull\n' "$1" >&2
  exit 97
}

# Index a pack from stdin, or from an uploaded file (@<name> in $state/in).
take_pack() {
  local nonce="$1" pack="$2" file
  case "$pack" in
    0) return 0 ;;
    1) git -C "$repo" index-pack --stdin --fix-thin >/dev/null 2>"$state/out/$nonce.pack-error" ||
      needfull "$nonce" ;;
    @*)
      file="${pack#@}"
      case "$file" in
        "" | */* | .*) echo "boatparty runner: bad pack name $file" >&2; exit 2 ;;
      esac
      file="$state/in/$file"
      if [[ ! -f "$file" ]]; then
        echo "boatparty runner: the uploaded pack is missing" >"$state/out/$nonce.pack-error"
        needfull "$nonce"
      fi
      if ! git -C "$repo" index-pack --stdin --fix-thin <"$file" >/dev/null 2>"$state/out/$nonce.pack-error"; then
        rm -f "$file"
        needfull "$nonce"
      fi
      rm -f "$file"
      ;;
    *) echo "boatparty runner: bad pack argument $pack" >&2; exit 2 ;;
  esac
  rm -f "$state/out/$nonce.pack-error"
}

# head mode: record the HEAD commit as a shallow boundary (once it exists).
mark_shallow() {
  local head="$1" file="$repo/.git/shallow"
  git -C "$repo" cat-file -e "$head^{commit}" 2>/dev/null || return 0
  if [[ ! -f "$file" ]] || ! grep -qx "$head" "$file"; then
    printf '%s\n' "$head" >>"$file"
  fi
}

# full mode: forget every boundary whose parents are all present now.
deepen() {
  local file="$repo/.git/shallow" sha parent keep
  [[ -f "$file" ]] || return 0
  : >"$file.boatparty"
  while IFS= read -r sha; do
    [[ -z "$sha" ]] && continue
    keep=0
    if git -C "$repo" cat-file -e "$sha^{commit}" 2>/dev/null; then
      while IFS= read -r parent; do
        git -C "$repo" cat-file -e "$parent" 2>/dev/null || keep=1
      done < <(git -C "$repo" cat-file commit "$sha" | sed -n '/^$/q; s/^parent //p')
    fi
    if [[ "$keep" == 1 ]]; then printf '%s\n' "$sha" >>"$file.boatparty"; fi
  done <"$file"
  if [[ -s "$file.boatparty" ]]; then
    mv "$file.boatparty" "$file"
  else
    rm -f "$file" "$file.boatparty"
  fi
}

trailer() {
  printf '\n%s %s %s %s%s\n' "$1" "$2" "$3" "$4" "${5:+ $5}" >&2
}

ensure_repo() {
  lock_checkout
  if [[ ! -d "$repo/.git" ]]; then
    mkdir -p "$repo"
    git init -q "$repo"
    git -C "$repo" config core.checkStat minimal
    git -C "$repo" config core.trustctime false
    git -C "$repo" config advice.detachedHead false
  fi
  unlock_checkout
}

# Mirror the client's branches, tags and default remote branch: set every
# listed ref and delete mirrored refs the client no longer has. The
# checked-out branch follows HEAD and is never deleted here.
mirror_refs() {
  local branch="$1" refs_file="$2"
  {
    awk 'NF == 2 { print "update " $2 " " $1 }' "$refs_file"
    git for-each-ref --format='%(refname)' refs/heads refs/tags refs/remotes |
      awk -v keep="refs/heads/$branch" -v list="$refs_file" '
        FILENAME == list { if (NF == 2) want[$2] = 1; next }
        !($0 in want) && $0 != keep { print "delete " $0 }
      ' "$refs_file" -
  } | git update-ref --no-deref --stdin
}
