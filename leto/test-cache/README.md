# Leto test cache runner

`leto-test-runner` is a deterministic Stage 1 test-result cache runner for
`cargo-nextest` on x86-64 Linux (glibc). It runs as nextest's target runner,
executes pure misses inside a Landlock ABI 6+ and seccomp sandbox under a
ptrace observer, stores verified passes encrypted by key, and replays identical
passes across worktrees.

The crate is a separate Cargo workspace from `sccache`.

```sh
cd leto/test-cache
cargo build --release --locked
runner="$PWD/target/release/leto-test-runner"
cd /path/to/project
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER="$runner" cargo nextest run
```

## Configuration

| Variable | Purpose |
|---|---|
| `LETO_TEST_CACHE` | `active` (default, also accepts `on`), `gate` (strict first-20 + 5% verification and mandatory event log), `replay` (read-only), or `off` (direct exec). Unknown values log a diagnostic and exec directly. |
| `LETO_TEST_CACHE_DIR` | Store override. Defaults to `~/.cache/leto-test-results/v1`. |
| `LETO_TEST_CACHE_PROJECT` | Stable project name across worktrees for quarantine and reporting. Defaults to the worktree's directory name. |
| `LETO_TEST_CACHE_WORKSPACE` | Absolute worktree root when nextest omits `NEXTEST_WORKSPACE_ROOT`. |
| `LETO_TEST_CACHE_ENV` | Comma-separated additional keyed env names and prefix patterns ending in `*`. Values enter only the key hash and AEAD output key; logs and reports never persist them. |
| `LETO_TEST_CACHE_SEED_HOME` | Optional absolute path to a real (non-symlink) seed directory for tests needing an ephemeral writable `HOME`. Must match the caller's `HOME` and every variable in `LETO_TEST_CACHE_HOME_ALIASES`, and must not contain `LETO_TEST_CACHE_DIR` or the checkout. |
| `LETO_TEST_CACHE_HOME_ALIASES` | Optional comma-separated env var names (e.g. `MARKETS_FIXTURE_HOME`) bound to the materialized sandbox `<temp>/home`. Requires `LETO_TEST_CACHE_SEED_HOME`. |
| `SCCACHE_BASEDIRS` | Colon-separated absolute roots for path-env normalisation in addition to the worktree. |

## Modes

- **`active`** (default): reads and stores passes under `~/.cache/leto-test-results/v1`, records negative entries for impure tests, and runs a lock-free deterministic 2% parity verification sample per `(run_id, key)`. Any exit-status/signal mismatch exits `125`, deletes the entry, and atomically quarantines `(project, binary_id, test)` for 30 days (including same-run retries); a passing run whose stdout/stderr changed is quarantined for 30 days and returns its real passing status. If the store or log is unavailable before execution, logs a diagnostic and falls back to plain execution.
- **`gate`**: strict CI/gate mode. Verifies the first 20 hits in each run plus a 5% deterministic sample of remaining hits, and exits `125` if the event log cannot be written.
- **`replay`**: read-only cache hits. Never writes digest memos, closure memos, results, or quarantine records.
- **`off`**: execs the test binary directly.

All caching modes bypass retries (`NEXTEST_ATTEMPT != 1`), stress runs, `LLVM_PROFILE_FILE`, `--list`, non-exact invocations, and `LD_PRELOAD`.

## Cache key and sandbox invariants

The Stage 1 key covers:

- Test binary BLAKE3 content digest and transitive glibc shared-library closure digests (with TOCTOU stamps verified before and after execution).
- Exact argument bytes and observer/sandbox policy profile digests.
- Filtered environment (`CARGO_PKG_*`, `LANG`, `LC_*`, `TZ`, `RUST_*`, `PROPTEST_*`, `LETO_TEST_CACHE_ENV`, plus rebased `CARGO_MANIFEST_DIR` / `NEXTEST_WORKSPACE_ROOT` and their original lengths).
- Kernel release, architecture, and host topology snapshot (`/proc/sys/kernel/random/boot_id`, `sched_getaffinity` CPU mask, `Cpus_allowed_list`, `Mems_allowed_list`, CPU/NUMA online/distance/cpulist/MemTotal attributes, and sorted `/sys/class/{net,nvme}` device presence and `numa_node` values).
- Optional `LETO_TEST_CACHE_SEED_HOME` tree digest (descriptor-relative `O_NOFOLLOW` walk refusing symlinks, special files, >128 entries, >4 MiB, or depth >16) and sorted `LETO_TEST_CACHE_HOME_ALIASES`.

Sandboxed misses execute with:

- Landlock ABI 6+ restricting file reads, writes, execution, and truncation to the executable, its shared libraries, a private writable `TMPDIR` (containing materialized `<temp>/home` when seeded), `/etc/ld.so.cache`, `/proc`, `/sys/fs/cgroup`, `/dev/null` (read/write/truncate), `/dev/urandom`, and exact pinned static sysfs topology files (blocking volatile `cpufreq`, `cpuidle`, `vmstat`, and arbitrary `/sys/devices`). `READ_DIR` is omitted from Landlock so no-follow dirfd walkers can open strict ancestors of the checkout or `TMPDIR` (`O_PATH`, `O_RDONLY|O_DIRECTORY`, or `O_RDONLY`), while directory listing (`getdents`/`getdents64`) remains enforced by the observer.
- Seccomp trapping `socket` to `EACCES` and killing `execve`, `io_uring_setup`, `open_by_handle_at`, `pidfd_getfd`, `ptrace`, `process_vm_{read,write}v`, and `seccomp`.
- Ptrace observer tracking metadata probes, `getdents`/`getdents64` listings, `memfd_create`-owned descriptors, denials, and descendants. Any denial or non-allowlisted read/write/probe/listing marks the run impure, reruns plain once, and caches an `impure` marker (with its first observed `reason`) for 7 days. Subsequent reruns of known-impure keys log `observer: {"skipped": "known-impure", "reason": ...}` (reserving `"unavailable"` for real observer/sandbox/store failures).

Entries expire after 7 days; each of the 256 shards evicts oldest entries at 4 MiB (1 GiB total). Outputs above 1 MiB are not stored. Stored stdout/stderr are authenticated and encrypted with XChaCha20-Poly1305 keyed from the keyed environment and seed digest.

## Reporting

```sh
python3 report.py --gate-summary --run-id "$run_id"
python3 report.py --week 2026-W49
```

`--gate-summary` selects the latest `gate` or `active` run matching `--run-id` / `--worktree` (override with `--mode`) and exits nonzero on verification mismatches.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tests -p test_report.py
```
