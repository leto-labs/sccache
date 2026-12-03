#!/usr/bin/env bash
set -euo pipefail

runner=$(realpath -- "$(dirname -- "$0")/prewarm.py")
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
tmp=$(mktemp -d)
prewarm_pid=
sampler_pid=

cleanup() {
  if [[ -n "$prewarm_pid" ]]; then
    kill "$prewarm_pid" 2>/dev/null || true
    wait "$prewarm_pid" 2>/dev/null || true
  fi
  if [[ -n "$sampler_pid" ]]; then
    kill "$sampler_pid" 2>/dev/null || true
    wait "$sampler_pid" 2>/dev/null || true
  fi
  rm -rf -- "$tmp"
}
trap cleanup EXIT

unset "${!CARGO_@}" "${!GIT_@}" "${!PREWARM_@}" "${!SCCACHE_@}"
unset RUSTC RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER RUSTFLAGS MAKEFLAGS MFLAGS
export HOME="$tmp/home" RUSTUP_HOME="$rustup_home" CARGO_HOME="$tmp/cargo" CARGO_NET_OFFLINE=true
export XDG_CACHE_HOME="$HOME/.cache" XDG_CONFIG_HOME="$HOME/.config"
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export SCCACHE_SERVER_PORT=4250 SCCACHE_CONF="$tmp/sccache.conf" SCCACHE_DIR="$tmp/sccache-cache"
export PATH="$tmp/bin:/usr/bin:$PATH" FIXTURE_CONTROL="$tmp/control"
export PREWARM_PROC_ROOT="$tmp/proc" PREWARM_CGROUP_ROOT="$tmp/cgroup"
export PREWARM_SCCACHE_BIN="$tmp/bin/sccache"
unset FIXTURE_EXTRA

repo="$tmp/main-repo"
state="$XDG_CACHE_HOME/leto-maintenance/prewarm/fixture"
checkout="$state/checkout"
config="$XDG_CONFIG_HOME/leto-prewarm/fixture.conf"
log="$state/prewarm.log"
mkdir -p -- "$FIXTURE_CONTROL" "$tmp/bin" "$repo/scripts" "$repo/crate/src" "$repo/.cargo" "$(dirname -- "$config")" \
  "$PREWARM_PROC_ROOT/self/task/1" "$PREWARM_PROC_ROOT/pressure" "$PREWARM_PROC_ROOT/100" "$PREWARM_CGROUP_ROOT/fixture"
: >"$SCCACHE_CONF"
: >"$FIXTURE_CONTROL/cargo.log"
: >"$FIXTURE_CONTROL/sccache.log"
printf '0 0\n' >"$FIXTURE_CONTROL/cpu"
printf '0::/fixture\n' >"$PREWARM_PROC_ROOT/self/cgroup"
printf '1 (prewarm) S 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n' >"$PREWARM_PROC_ROOT/self/stat"
printf '100\n' >"$PREWARM_PROC_ROOT/self/task/1/children"

set_cpu() {
  printf '%s %s\n' "$1" "$2" >"$FIXTURE_CONTROL/cpu.new"
  mv -- "$FIXTURE_CONTROL/cpu.new" "$FIXTURE_CONTROL/cpu"
}

set_memory() {
  printf 'MemTotal: 1000 kB\nMemAvailable: %s kB\n' "$1" >"$PREWARM_PROC_ROOT/meminfo.new"
  mv -- "$PREWARM_PROC_ROOT/meminfo.new" "$PREWARM_PROC_ROOT/meminfo"
}

set_pressure() {
  printf 'some avg10=99.00 avg60=%s avg300=0.00 total=10\n' "$1" >"$PREWARM_PROC_ROOT/pressure/cpu.new"
  mv -- "$PREWARM_PROC_ROOT/pressure/cpu.new" "$PREWARM_PROC_ROOT/pressure/cpu"
}

set_memory 500
python3 - <<'PY' &
import os
from pathlib import Path
import time

proc = Path(os.environ["PREWARM_PROC_ROOT"])
cgroup = Path(os.environ["PREWARM_CGROUP_ROOT"]) / "fixture"
control = Path(os.environ["FIXTURE_CONTROL"]) / "cpu"
clock_ticks = os.sysconf("SC_CLK_TCK")
cpus = 16

def write(path, contents):
    pending = path.with_suffix(".new")
    pending.write_text(contents)
    pending.replace(path)

started = previous = time.monotonic()
busy = own = 0
while True:
    busy_cpus, own_cpus = map(int, control.read_text().split())
    now = time.monotonic()
    busy += (now - previous) * busy_cpus
    own += (now - previous) * own_cpus
    previous = now
    idle_ticks = int(((now - started) * cpus - busy) * clock_ticks)
    write(cgroup / "cpu.stat", f"usage_usec {int(own * 1e6)}\n")
    ticks = int(own * clock_ticks)
    write(proc / "100/stat", f"100 (rustc) S 1 0 0 0 0 0 0 0 0 0 {ticks // 2} {ticks - ticks // 2} 0 0\n")
    write(proc / "stat", f"cpu {int(busy * clock_ticks)} 0 0 {idle_ticks // 2} {idle_ticks - idle_ticks // 2} 0 0 0 0 0\n"
          + "".join(f"cpu{i} 0 0 0 0 0 0 0 0 0 0\n" for i in range(cpus)))
    time.sleep(0.02)
PY
sampler_pid=$!

cat >"$tmp/bin/sccache" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ "$SCCACHE_SERVER_PORT" == 4250 ]]
[[ "$SCCACHE_CLIENT_SIDE" == required && "$SCCACHE_SERVER_AUTOSTART" == false && "$SCCACHE_RUST_INCREMENTAL" == cache-plain ]]
if [[ "$*" == '--show-stats --stats-format=json' ]]; then
  count=$(wc -l <"$FIXTURE_CONTROL/sccache.log")
  printf '{"effective_cache_mode":"ReadWrite","stats":{"compile_requests":%s,"cache_hits":{"counts":{}},"cache_misses":{"counts":{"Rust":%s}},"cache_writes":%s}}\n' \
    "$count" "$count" "$count"
  exit
fi
[[ ${1##*/} == rustc ]]
printf '%s|%s\n' "${SCCACHE_CLIENT_SIDE:-}" "$*" >>"$FIXTURE_CONTROL/sccache.log"
if [[ -e "$FIXTURE_CONTROL/hold" && " $* " == *' --crate-name fixture '* ]]; then
  printf '%s\n' "$BASHPID" >"$FIXTURE_CONTROL/rustc.pid"
  while [[ -e "$FIXTURE_CONTROL/hold" ]]; do sleep 0.1; done
fi
exec "$@"
EOF
chmod +x "$tmp/bin/sccache"

cat >"$tmp/bin/systemd-run" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1 $2 $3 $4" == '--user --scope --quiet --unit=leto-prewarm-command-'*.scope ]]
[[ "$LETO_BOUNDED" == 1 ]]
unit=${4#--unit=}
shift 4
printf '%s|%s\n' "$unit" "$*" >>"$FIXTURE_CONTROL/scopes.log"
while [[ $1 == -p ]]; do shift 2; done
[[ $1 == -- ]]
shift
if [[ -e "$FIXTURE_CONTROL/oom" ]]; then
  printf 'oom-kill\n' >"$FIXTURE_CONTROL/$unit"
  kill -KILL "$$"
fi
exec "$@"
EOF
cat >"$tmp/bin/systemctl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ $1 == --user && ${!#} == leto-prewarm-command-*.scope ]]
unit=${!#}
case $2 in
  stop) printf '%s\n' "$unit" >>"$FIXTURE_CONTROL/stops.log" ;;
  show)
    if [[ -f "$FIXTURE_CONTROL/$unit" ]]; then
      printf 'LoadState=loaded\nResult=%s\n' "$(cat "$FIXTURE_CONTROL/$unit")"
    else
      printf 'LoadState=not-found\nResult=success\n'
    fi
    ;;
  reset-failed) rm -- "$FIXTURE_CONTROL/$unit" ;;
  *) exit 2 ;;
esac
EOF
chmod +x "$tmp/bin/systemd-run" "$tmp/bin/systemctl"

cat >"$repo/scripts/cargo.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ ! -v CARGO_MAKEFLAGS && ! -v MAKEFLAGS && ! -v MFLAGS ]]
if [[ "$1" == metadata ]]; then exec cargo "$@"; fi
printf '%s|%s|%s|%s\n' "$*" "${FIXTURE_EXTRA:-}" "${SCCACHE_BASEDIRS:-}" "${SCCACHE_CLIENT_SIDE:-}" \
  >>"$FIXTURE_CONTROL/cargo.log"
if [[ -e "$FIXTURE_CONTROL/fail" ]]; then
  head -c 131072 /dev/zero | tr '\000' 'x' >&2
  printf '\nearlier stderr line\ndata-root guard rejected build\n\n  \n' >&2
  printf 'later stdout line\n'
  exit 65
fi
export RUSTC_WRAPPER="${FIXTURE_CONTROL%/*}/bin/sccache"
if [[ -e "$FIXTURE_CONTROL/busy-after" ]]; then
  cargo "$@"
  printf 'MemTotal: 1000 kB\nMemAvailable: 100 kB\n' >"$FIXTURE_CONTROL/meminfo"
  # PREWARM_* is deliberately absent from the wrapper environment.
  mv -- "$FIXTURE_CONTROL/meminfo" "${FIXTURE_CONTROL%/*}/proc/meminfo"
  exit
fi
exec cargo "$@"
EOF

cat >"$repo/Cargo.toml" <<'EOF'
[workspace]
members = ["crate"]
resolver = "3"

[profile.fast]
inherits = "release"
EOF
cat >"$repo/crate/Cargo.toml" <<'EOF'
[package]
name = "fixture"
version = "0.1.0"
edition = "2024"
rust-version = "1.85"

[lints.rust]
unsafe_code = "warn"

[lints.clippy]
all = "warn"
pedantic = "warn"
EOF
printf 'pub fn value() -> u8 { 1 }\n' >"$repo/crate/src/lib.rs"
printf '/target/\n' >"$repo/.gitignore"

git -C "$repo" init -q -b main
git -C "$repo" config user.name Fixture
git -C "$repo" config user.email fixture@example.invalid
git -C "$repo" add .
git -C "$repo" commit -qm initial
tip=$(git -C "$repo" rev-parse HEAD)

cat >"$config" <<EOF
PREWARM_REPO="$repo"
PREWARM_JOBS=1
PREWARM_POLL_SECONDS=0.1
PREWARM_PAUSE_AFTER=0.5
PREWARM_RESUME_AFTER=0.4
PREWARM_MAX_PAUSE_SECONDS=10
PREWARM_PAUSE_LOCKS="$tmp/missing.lock;$tmp/bench.lock"
FIXTURE_EXTRA='value from project config'
CARGO_MAKEFLAGS='-j --jobserver-auth=fifo:/nonexistent'
MAKEFLAGS='-j --jobserver-auth=fifo:/nonexistent'
MFLAGS='-j --jobserver-auth=fifo:/nonexistent'
EOF

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  if [[ -f "$log" ]]; then cat "$log" >&2; fi
  exit 1
}

run() {
  "$runner" fixture "$@" >"$tmp/run.log" || fail "prewarm command failed"
}

status_is() {
  python3 - "$state/status.json" "$1" "$2" <<'PY'
import json
import sys
from pathlib import Path

status = json.loads(Path(sys.argv[1]).read_text())
assert status["result"] == sys.argv[2], status
assert status["last_warmed_commit"] == (sys.argv[3] or None), status
for key in ("apparent_bytes", "allocated_bytes"):
    disk = status["disk"]
    assert disk["checkout"][key] == disk["source"][key] + disk["target"][key], disk
    if sys.argv[2] == "warmed" and not status.get("target_prune", {}).get("pruned"):
        assert disk["target"][key] > 0, disk
    if sys.argv[2] == "cleaned":
        assert disk["target"][key] == 0, disk
assert status["duration_seconds"] >= max(status["build_seconds"], status["paused_seconds"]), status
PY
}

retry_is() {
  python3 - "$state/status.json" "$@" <<'PY'
from datetime import datetime, timedelta
import json
import sys
from pathlib import Path

status = json.loads(Path(sys.argv[1]).read_text())
failures = int(sys.argv[2])
assert status["failures"] == failures, status
if failures:
    assert status["failed_tip"] == sys.argv[3], status
    if len(sys.argv) > 4:
        retry = datetime.fromisoformat(status["next_attempt_after"])
        finished = datetime.fromisoformat(status["finished_at"])
        assert abs(retry - finished - timedelta(minutes=int(sys.argv[4]))) < timedelta(seconds=10), status
else:
    assert all(status[key] is None for key in ("failed_tip", "next_attempt_after", "last_error")), status
PY
}

expire_retry() {
  python3 - "$state/status.json" <<'PY'
import json
import sys
from pathlib import Path

path = Path(sys.argv[1])
status = json.loads(path.read_text())
status["next_attempt_after"] = "2000-01-01T00:00:00+00:00"
path.write_text(json.dumps(status))
PY
}

change_tip() {
  printf 'pub fn value() -> u8 { %s }\n' "$1" >"$repo/crate/src/lib.rs"
  git -C "$repo" add .
  git -C "$repo" commit -qm "value $1"
  tip=$(git -C "$repo" rev-parse HEAD)
}

wait_for() {
  local end=$((SECONDS + 15))
  until "$@"; do
    ((SECONDS < end)) || fail "timed out waiting for $*"
    sleep 0.05
  done
}

settled() {
  wait "$prewarm_pid" || fail "background prewarm failed"
  prewarm_pid=
}

process_stopped() {
  ps -o state= -p "$1" | grep -qx T
}

resume_count_is() {
  [[ $(grep -c 'resumed pid=' "$tmp/background.log") == "$1" ]]
}

wait_for test -s "$PREWARM_PROC_ROOT/stat"
SCCACHE_CLIENT_SIDE=0 run
status_is warmed "$tip"
[[ $(wc -l <"$FIXTURE_CONTROL/cargo.log") == 2 ]] || fail "expected both Cargo commands"
grep -Fxq "check --workspace --all-targets -j 1|value from project config|$checkout|required" \
  "$FIXTURE_CONTROL/cargo.log" || fail "expected project env, checkout-based normalization and client-side mode"
grep -Fxq "test --workspace --no-run -j 1|value from project config|$checkout|required" \
  "$FIXTURE_CONTROL/cargo.log" || fail "missing default test build"
grep -Eq '^required[|].*--crate-name fixture' "$FIXTURE_CONTROL/sccache.log" || fail "sccache did not get client-side mode"
grep -q 'MemoryMax=8G -p MemorySwapMax=0 .* -p OOMPolicy=kill -p CPUWeight=idle' \
  "$FIXTURE_CONTROL/scopes.log" || fail "missing default cap or idle scope properties"
grep -Eq 'shared sccache delta \{"compile_requests": [1-9]' "$log" || fail "missing stats delta"
[[ ! -e "$repo/target" ]] || fail "canonical repo received build output"
printf 'ok - spare CPU starts a client-side build with project env, private jobs, stats and disk status\n'

run
status_is unchanged "$tip"
[[ $(wc -l <"$FIXTURE_CONTROL/cargo.log") == 2 ]] || fail "unchanged tip rebuilt"
printf 'ok - unchanged tip skips Cargo\n'

printf '[env.SCCACHE_BASEDIRS]\nvalue = ""\nrelative = true\n' >"$repo/.cargo/config.toml"
change_tip 2
git -C "$repo" pack-refs --all
printf 'SCCACHE_CLIENT_SIDE=0\n' >>"$config"
SCCACHE_CLIENT_SIDE=1 run
status_is warmed "$tip"
[[ $(git -C "$checkout" rev-parse HEAD) == "$tip" ]] || fail "checkout did not advance"
[[ $(wc -l <"$FIXTURE_CONTROL/cargo.log") == 4 ]] || fail "new tip did not build"
tail -n 2 "$FIXTURE_CONTROL/cargo.log" | grep -Fxq 'check --workspace --all-targets -j 1|value from project config||required' \
  || fail "Cargo did not get required client-side mode or its configured basedirs"
sed -i '/^SCCACHE_CLIENT_SIDE=/d' "$config"
printf 'ok - new packed branch tip builds with Cargo-configured basedirs and required client-side mode\n'

last_warmed=$tip
change_tip 3
set_cpu 16 0
run
status_is deferred "$last_warmed"
retry_is 0
[[ $(wc -l <"$FIXTURE_CONTROL/cargo.log") == 4 ]] || fail "started Cargo without spare CPU"
[[ $(git -C "$checkout" rev-parse HEAD) == "$last_warmed" ]] || fail "fetched without spare CPU"
grep -q 'deferred .*: spare CPU' "$tmp/run.log" || fail "missing CPU deferral reason"
printf 'ok - a busy host with no spare CPU defers an unwarmed tip\n'

set_cpu 0 0
touch "$FIXTURE_CONTROL/hold"
"$runner" fixture >"$tmp/background.log" &
prewarm_pid=$!
wait_for test -s "$FIXTURE_CONTROL/rustc.pid"
run
grep -q 'pre-warm already running' "$tmp/run.log" || fail "lock allowed overlapping builds"
status_is deferred "$last_warmed"
printf 'ok - an active build holds the project lock\n'

set_cpu 16 0
wait_for grep -q 'paused pid=.*spare CPU' "$tmp/background.log"
rustc_pid=$(cat "$FIXTURE_CONTROL/rustc.pid")
read -r cargo_pid < <(ps -o pgid= -p "$rustc_pid")
for pid in "$cargo_pid" "$rustc_pid"; do
  wait_for process_stopped "$pid"
done
printf 'ok - sustained CPU shortage stops the Cargo group\n'
set_cpu 0 0
wait_for grep -q 'resumed pid=' "$tmp/background.log"
printf 'ok - sustained CPU recovery resumes the Cargo group\n'

set_memory 100
wait_for grep -q 'paused pid=.*available memory' "$tmp/background.log"
wait_for process_stopped "$rustc_pid"
set_memory 175
sleep 0.7
process_stopped "$rustc_pid" || fail "resumed before memory reached its recovery margin"
set_memory 250
wait_for resume_count_is 2
printf 'ok - low memory pauses Cargo until available memory clears the recovery margin\n'

set_pressure 90
wait_for grep -q 'paused pid=.*CPU pressure avg60' "$tmp/background.log"
wait_for process_stopped "$rustc_pid"
set_pressure 20
wait_for resume_count_is 3
printf 'ok - enabled CPU pressure gate pauses Cargo until avg60 drops\n'

exec {bench_lock}>"$tmp/bench.lock"
flock -x "$bench_lock"
wait_for grep -q 'paused pid=.*pause lock .*bench.lock is held' "$tmp/background.log"
wait_for process_stopped "$rustc_pid"
sleep 0.5
process_stopped "$rustc_pid" || fail "resumed while a pause lock was held"
flock -u "$bench_lock"
exec {bench_lock}>&-
wait_for resume_count_is 4
grep -q 'resumed pid=.*pause locks free' "$tmp/background.log" || fail "lock release did not resume Cargo"
printf 'ok - an exclusively held pause lock stops Cargo until it is released\n'

rm -- "$FIXTURE_CONTROL/hold"
settled
status_is warmed "$tip"

last_warmed=$tip
change_tip 4
export PREWARM_COMMANDS='check --workspace --all-targets'
rm -- "$FIXTURE_CONTROL/rustc.pid"
touch "$FIXTURE_CONTROL/hold"
set_cpu 16 16
set_pressure 90
PREWARM_MAX_CPU_PRESSURE=0 "$runner" fixture >"$tmp/background.log" &
prewarm_pid=$!
wait_for test -s "$FIXTURE_CONTROL/rustc.pid"
sleep 0.8
if grep -q 'paused pid=' "$tmp/background.log"; then fail "own CPU or disabled pressure gate paused Cargo"; fi
rm -- "$FIXTURE_CONTROL/hold"
settled
status_is warmed "$tip"
printf 'ok - subtracting own cgroup CPU keeps Cargo running on a busy host with the pressure gate disabled\n'

change_tip 5
PREWARM_CGROUP_ROOT="$tmp/missing-cgroup" PREWARM_MAX_CPU_PRESSURE=0 run
status_is warmed "$tip"
printf 'ok - process-tree CPU accounting works without cgroup usage\n'

last_warmed=$tip
change_tip 6
set_cpu 0 0
set_pressure 20
sed -i 's/PREWARM_MAX_PAUSE_SECONDS=10/PREWARM_MAX_PAUSE_SECONDS=0.5/' "$config"
rm -- "$FIXTURE_CONTROL/rustc.pid"
touch "$FIXTURE_CONTROL/hold"
"$runner" fixture >"$tmp/background.log" &
prewarm_pid=$!
wait_for test -s "$FIXTURE_CONTROL/rustc.pid"
set_cpu 16 0
settled
status_is deferred "$last_warmed"
retry_is 0
grep -q 'maximum pause time reached' "$tmp/background.log" || fail "build did not time out"
rustc_pid=$(cat "$FIXTURE_CONTROL/rustc.pid")
if ps -o state= -p "$rustc_pid" | grep -Eq '^[^ZX]$'; then
  fail "pause timeout left the compiler running"
fi
rm -- "$FIXTURE_CONTROL/hold"
set_cpu 0 0
run
status_is warmed "$tip"
printf 'ok - running out of pause allowance defers without backoff\n'

last_warmed=$tip
change_tip 7
export PREWARM_COMMANDS='test --workspace --no-run --profile fast;check --workspace --all-targets'
export PREWARM_COMMAND_TIMEOUTS='10;20'
export PREWARM_MEMORY_MAX=96M
: >"$FIXTURE_CONTROL/cargo.log"
touch "$FIXTURE_CONTROL/busy-after"
run
status_is deferred "$last_warmed"
retry_is 0
[[ $(wc -l <"$FIXTURE_CONTROL/cargo.log") == 1 ]] || fail "later command ran after memory became scarce"
grep -Fq '"deferred_command": "check --workspace --all-targets"' "$state/status.json" \
  || fail "deferred command missing from status"
rm -- "$FIXTURE_CONTROL/busy-after"
set_memory 500
: >"$FIXTURE_CONTROL/cargo.log"
run
status_is warmed "$tip"
mapfile -t commands < <(cut -d '|' -f 1 "$FIXTURE_CONTROL/cargo.log")
[[ ${commands[*]} == 'test --workspace --no-run --profile fast -j 1 check --workspace --all-targets -j 1' ]] \
  || fail "commands did not run in configured order"
python3 - "$state/status.json" <<'PY'
import json
import sys
status = json.load(open(sys.argv[1]))
assert [(c["result"], c["budget_seconds"]) for c in status["commands"]] == [
    ("succeeded", 10), ("succeeded", 20)
], status
PY
grep -q 'MemoryMax=96M -p MemorySwapMax=0' "$FIXTURE_CONTROL/scopes.log" || fail "custom memory cap missing"
printf 'ok - command order, individual budgets, custom memory cap and per-command admission\n'

last_warmed=$tip
change_tip 8
: >"$FIXTURE_CONTROL/cargo.log"
rm -- "$FIXTURE_CONTROL/rustc.pid"
touch "$FIXTURE_CONTROL/hold"
if PREWARM_COMMAND_TIMEOUTS='1;20' "$runner" fixture >"$tmp/run.log"; then
  fail "expired command budget reported success"
fi
status_is timed_out "$last_warmed"
retry_is 1 "$tip" 7
grep -q '"error": "command time budget reached (1s)"' "$state/status.json" || fail "timeout reason missing"
[[ $(wc -l <"$FIXTURE_CONTROL/cargo.log") == 1 ]] || fail "a command ran after the timeout"
rustc_pid=$(cat "$FIXTURE_CONTROL/rustc.pid")
if ps -o state= -p "$rustc_pid" | grep -Eq '^[^ZX]$'; then
  fail "command timeout left the compiler running"
fi
rm -- "$FIXTURE_CONTROL/hold"
printf 'ok - command timeout kills the compiler group and starts backoff\n'

expire_retry
touch "$FIXTURE_CONTROL/oom"
if "$runner" fixture >"$tmp/run.log"; then fail "scope OOM reported success"; fi
status_is oom "$last_warmed"
retry_is 2 "$tip" 14
grep -q 'command scope OOM kill (MemoryMax=96M)' "$state/status.json" || fail "scope OOM reason missing"
[[ $(wc -l <"$FIXTURE_CONTROL/cargo.log") == 1 ]] || fail "a command ran after the OOM kill"
diff -u <(cut -d '|' -f 1 "$FIXTURE_CONTROL/scopes.log") "$FIXTURE_CONTROL/stops.log" \
  || fail "command scopes were not stopped"
rm -- "$FIXTURE_CONTROL/oom"
expire_retry
run
status_is warmed "$tip"
retry_is 0
printf 'ok - scope OOM records the reason and counts toward backoff, and success clears it\n'

last_warmed=$tip
change_tip 9
touch "$FIXTURE_CONTROL/fail"
export PREWARM_BACKOFF_MAX_MINUTES=30
: >"$FIXTURE_CONTROL/cargo.log"
for delay in 7 14 28 30 30; do
  failure_count=$(($(wc -l <"$FIXTURE_CONTROL/cargo.log") + 1))
  if "$runner" fixture >"$tmp/run.log"; then fail "failing build reported success"; fi
  status_is failed "$last_warmed"
  retry_is "$failure_count" "$tip" "$delay"
  run
  grep -Fq '"result": "backoff"' "$state/status.json" || fail "retry did not back off"
  retry_is "$failure_count" "$tip"
  [[ $(wc -l <"$FIXTURE_CONTROL/cargo.log") == "$failure_count" ]] || fail "ran Cargo during backoff"
  python3 - "$state/status.json" <<'PY'
import json
import sys
from pathlib import Path

error = json.loads(Path(sys.argv[1]).read_text())["last_error"]
assert error == {
    "command": "bash scripts/cargo.sh test --workspace --no-run --profile fast -j 1",
    "line": "data-root guard rejected build",
}, error
PY
  expire_retry
done
if "$runner" fixture >"$tmp/run.log"; then fail "failing build reported success"; fi
change_tip 10
if "$runner" fixture >"$tmp/run.log"; then fail "new tip did not attempt a build"; fi
retry_is 1 "$tip" 7
expire_retry
exec {bench_lock}>"$tmp/bench.lock"
flock -x "$bench_lock"
run
status_is deferred "$last_warmed"
retry_is 1 "$tip"
flock -u "$bench_lock"
exec {bench_lock}>&-
rm -- "$FIXTURE_CONTROL/fail"
run
status_is warmed "$tip"
retry_is 0
unset PREWARM_BACKOFF_MAX_MINUTES
printf 'ok - same-tip failures back off up to the cap, record the last stderr line and reset on tip change or success\n'

change_tip 11
mkdir -p "$checkout/artifacts"
dd if=/dev/zero of="$checkout/artifacts/stale" bs=1M count=2 status=none
CARGO_TARGET_DIR="$checkout/artifacts" PREWARM_TARGET_MAX_GIB=0 run
[[ -f "$checkout/artifacts/stale" ]] || fail "disabled cap removed existing artifacts"
if grep -Fq '"target_prune"' "$state/status.json"; then fail "disabled cap measured outputs"; fi
change_tip 12
mkdir -p "$tmp/outside"
touch "$tmp/outside/keep"
ln -s "$tmp/outside" "$checkout/artifacts/linked"
CARGO_TARGET_DIR="$checkout/artifacts" CARGO_BUILD_BUILD_DIR="$checkout/build-artifacts" \
  PREWARM_TARGET_MAX_GIB=0.001 run
status_is warmed "$tip"
[[ ! -e "$checkout/artifacts" && ! -e "$checkout/build-artifacts" && -d "$checkout/target" \
  && -f "$checkout/crate/src/lib.rs" && -f "$tmp/outside/keep" ]] \
  || fail "cap did not clean only the configured Cargo output directory"
python3 - "$state/status.json" <<'PY'
import json
import sys
from pathlib import Path

report = json.loads(Path(sys.argv[1]).read_text())["target_prune"]
assert report["before_bytes"] > report["cap_bytes"] > report["after_bytes"] == 0, report
assert report["pruned"] == ["artifacts", "build-artifacts"], report
PY
printf 'ok - over-cap output is fully cleaned after success and the cap can be disabled\n'

cat >"$tmp/bin/timeout" <<'EOF'
#!/usr/bin/env bash
[[ "$*" == '--kill-after=1 30 du --null --summarize --total --block-size=1 -- '* ]] || exit 2
exit 124
EOF
chmod +x "$tmp/bin/timeout"
change_tip 13
run
status_is warmed "$tip"
[[ ! -e "$checkout/target" ]] || fail "timed-out measurement did not clean the target"
grep -Fq '"reason": "measurement_timeout"' "$state/status.json" || fail "missing measurement timeout reason"
rm -- "$tmp/bin/timeout"
printf 'ok - an output measurement timeout triggers a full clean\n'

change_tip 14
run
status_is warmed "$tip"
if CARGO_TARGET_DIR="$tmp/outside" "$runner" fixture --clean >"$tmp/run.log"; then
  fail "clean accepted an external Cargo target"
fi
[[ -f "$tmp/outside/keep" && -d "$checkout/target" ]] || fail "clean removed output before validating paths"
run --clean
status_is cleaned "$tip"
[[ ! -e "$checkout/target" && ! -e "$repo/target" ]] || fail "clean left build output"
printf 'ok - clean reclaims checkout output, keeps the marker, and refuses external paths\n'

cat >"$tmp/bin/stat" <<'EOF'
#!/usr/bin/env bash
[[ "$*" == '-f -c %T .' ]] || exit 1
printf 'btrfs\n'
EOF
cat >"$tmp/bin/compsize" <<'EOF'
#!/usr/bin/env bash
[[ "$*" == '-b .' ]] || exit 2
printf 'direct\n' >>"$FIXTURE_CONTROL/compsize.log"
exit 1
EOF
cat >"$tmp/bin/sudo" <<'EOF'
#!/usr/bin/env bash
[[ "$*" == '-n compsize -b .' ]] || exit 2
printf 'sudo\n' >>"$FIXTURE_CONTROL/compsize.log"
printf 'fixture compressed bytes\n'
EOF
chmod +x "$tmp/bin/stat" "$tmp/bin/compsize" "$tmp/bin/sudo"
run
status_is unchanged "$tip"
[[ $(cat "$FIXTURE_CONTROL/compsize.log") == $'direct\nsudo' ]] || fail "wrong compsize invocation order"
grep -q '"compsize": "fixture compressed bytes"' "$state/status.json" || fail "missing stats in JSON"
grep -q '"compsize": "fixture compressed bytes"' "$log" || fail "missing stats in log"
printf 'ok - btrfs disk report falls back to noninteractive compsize and records its output\n'

# PREWARM_TEST_BTRFS_DIR points this at a btrfs folder; elsewhere it checks the no-op.
probe=$(mktemp -d -p "${PREWARM_TEST_BTRFS_DIR:-$tmp}")
mkdir -p -- "$probe/state/checkout/target/debug/deps"
python3 -I - "$runner" "$probe/state" <<'PY' || fail "compression property"
import importlib.util, io, os, subprocess, sys
spec = importlib.util.spec_from_file_location("prewarm", sys.argv[1])
prewarm = importlib.util.module_from_spec(spec)
spec.loader.exec_module(prewarm)
state = sys.argv[2]
log = io.StringIO()
prewarm.ensure_compression(state, "zstd:1", log)
fstype = subprocess.run(["/usr/bin/stat", "-f", "-c", "%T", state], capture_output=True, text=True).stdout.strip()
dirs = [root for root, _, _ in os.walk(state)]
if fstype == "btrfs":
    assert all(os.getxattr(d, "btrfs.compression") == b"zstd:1" for d in dirs), dirs
    assert f"and {len(dirs) - 1} existing directories" in log.getvalue(), log.getvalue()
    log = io.StringIO()
    prewarm.ensure_compression(state, "zstd:1", log)
    assert log.getvalue() == "", log.getvalue()
    print("btrfs")
else:
    assert "compression property not set" in log.getvalue(), log.getvalue()
    print(fstype)
PY
rm -rf -- "$probe"
printf 'ok - pre-warm folder gets a btrfs compression property, inherited by new outputs\n'

# Submodule sync: top-level only (non-recursive), --reference from canonical
# repo when available, forced update on commit bumps/dirty state, URL sync,
# and clean fallback when the canonical repo has no local module gitdir.
export GIT_CONFIG_GLOBAL="$tmp/gitconfig"
git config --global protocol.file.allow always
sub_nested=$tmp/sub-nested
sub_origin=$tmp/sub-origin
sub_mirror=$tmp/sub-mirror
git init -q -b main "$sub_nested"
git -C "$sub_nested" config user.name Test
git -C "$sub_nested" config user.email test@example.com
printf 'nested\n' >"$sub_nested/deep.txt"
git -C "$sub_nested" add deep.txt
git -C "$sub_nested" commit -q -m 'nested'

git init -q -b main "$sub_origin"
git -C "$sub_origin" config user.name Test
git -C "$sub_origin" config user.email test@example.com
printf 'sub v1\n' >"$sub_origin/version.txt"
git -C "$sub_origin" add version.txt
git -C "$sub_origin" submodule -q add "$sub_nested" nested
git -C "$sub_origin" commit -q -m 'sub v1'

git -C "$repo" submodule -q add "$sub_origin" third_party/sub
git -C "$repo" commit -q -m 'add submodule'
tip=$(git -C "$repo" rev-parse HEAD)

run
status_is warmed "$tip"
[[ $(cat "$checkout/third_party/sub/version.txt") == 'sub v1' ]] || fail "submodule was not initialized"
[[ ! -e "$checkout/third_party/sub/nested/deep.txt" ]] || fail "nested sub-submodule must not be cloned"
alt_file=$checkout/.git/modules/third_party/sub/objects/info/alternates
[[ -f "$alt_file" && $(cat "$alt_file") == "$repo/.git/modules/third_party/sub/objects" ]] \
  || fail "submodule did not reuse canonical repo objects via --reference"

# Bump submodule commit, dirty the prewarm submodule tree, and switch URL in .gitmodules.
git clone -q "$sub_origin" "$sub_mirror"
git -C "$sub_mirror" config user.name Test
git -C "$sub_mirror" config user.email test@example.com
printf 'sub v2\n' >"$sub_mirror/version.txt"
git -C "$sub_mirror" add version.txt
git -C "$sub_mirror" commit -q -m 'sub v2'
git -C "$repo" config --file .gitmodules submodule.third_party/sub.url "$sub_mirror"
git -C "$repo" submodule -q sync
git -C "$repo/third_party/sub" fetch -q "$sub_mirror" main
git -C "$repo/third_party/sub" checkout -q FETCH_HEAD
git -C "$repo" add .gitmodules third_party/sub
git -C "$repo" commit -q -m 'bump submodule and url'
tip=$(git -C "$repo" rev-parse HEAD)
printf 'dirty\n' >"$checkout/third_party/sub/version.txt"

run
status_is warmed "$tip"
[[ $(cat "$checkout/third_party/sub/version.txt") == 'sub v2' ]] || fail "submodule did not sync URL and force-update"
[[ ! -e "$checkout/third_party/sub/nested/deep.txt" ]] || fail "nested sub-submodule cloned on update"

# Fallback without canonical .git/modules (e.g. canonical repo on a branch without the module).
rm -rf -- "$checkout" "$repo/.git/modules" "$state/last-warmed"
run
status_is warmed "$tip"
[[ $(cat "$checkout/third_party/sub/version.txt") == 'sub v2' ]] || fail "submodule fallback without canonical ref failed"
[[ ! -f "$alt_file" ]] || fail "unexpected alternates without canonical module"
[[ ! -e "$checkout/third_party/sub/nested/deep.txt" ]] || fail "nested sub-submodule cloned on fallback"
printf 'ok - submodules sync non-recursively, reuse canonical objects when present, and handle URL/commit updates\n'
