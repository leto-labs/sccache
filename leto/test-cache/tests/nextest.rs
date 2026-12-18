use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

const RUNNER: &str = env!("CARGO_BIN_EXE_leto-test-runner");
const RUNNER_ENV: &str = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER";

struct Scratch(PathBuf);

impl Scratch {
    fn create() -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("leto-cache-{}-{stamp}", std::process::id()));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir(root.join(".config")).unwrap();
        for path in [
            "Cargo.toml",
            "fixture.txt",
            "src/lib.rs",
            ".config/nextest.toml",
        ] {
            fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/toy")
                    .join(path),
                root.join(path),
            )
            .unwrap();
        }
        Self(root)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cargo(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO"));
    command
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env_remove(RUNNER_ENV)
        .env_remove("TERM")
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "")
        .env_remove("LETO_TEST_CACHE")
        .env_remove("LETO_TEST_CACHE_SEED_HOME")
        .env_remove("LETO_TEST_CACHE_HOME_ALIASES");
    command
}

fn harness(root: &Path) -> PathBuf {
    fs::read_dir(root.join("target/debug/deps"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension().is_none()
                && path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("shadow_toy-")
        })
        .unwrap()
}

fn configure(command: &mut Command, root: &Path, test: &str) {
    command
        .current_dir(root)
        .env_remove("LETO_TEST_CACHE")
        .env_remove("LETO_TEST_CACHE_SEED_HOME")
        .env_remove("LETO_TEST_CACHE_HOME_ALIASES")
        .env("LETO_TEST_CACHE_DIR", root.join("stage1"))
        .env("NEXTEST_BINARY_ID", "shadow-toy")
        .env("CARGO_MANIFEST_DIR", root)
        .env("NEXTEST_WORKSPACE_ROOT", root)
        .env("NEXTEST_TEST_NAME", test)
        .env("NEXTEST_ATTEMPT", "1");
}

fn details(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

fn stage_command(root: &Path, binary: &Path, test: &str, mode: &str, run: &str) -> Command {
    let mut command = Command::new(RUNNER);
    configure(&mut command, root, test);
    command
        .env("LETO_TEST_CACHE", mode)
        .env("NEXTEST_RUN_ID", run)
        .env_remove("TOY_UNKEYED")
        .arg(binary)
        .args(["--exact", test, "--nocapture"]);
    if matches!(
        test,
        "tests::private_temp"
            | "tests::explicit_exit"
            | "tests::swallowed_denial"
            | "tests::metadata_only"
            | "tests::verification"
            | "tests::verification_signal"
            | "tests::prints_keyed_values"
            | "tests::sysfs_topology"
            | "tests::sysfs_volatile"
            | "tests::dev_null_write"
            | "tests::owned_memfd"
            | "tests::ancestor_dir_open_walk"
            | "tests::seeded_home"
    ) {
        command.arg("--ignored");
    }
    command
}

fn stage_records(root: &Path) -> Vec<Value> {
    files_under(&root.join("stage1/runs"))
        .iter()
        .flat_map(|file| {
            fs::read_to_string(file)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn stage_entry(root: &Path, record: &Value) -> PathBuf {
    let key = record["key"].as_str().unwrap();
    root.join("stage1").join(&key[..2]).join(key)
}

fn reject_syscall(command: &mut Command, syscall: libc::c_long, option: Option<i32>) {
    let statement = |code, k| libc::sock_filter {
        code,
        jt: 0,
        jf: 0,
        k,
    };
    let equals = |k, jf| libc::sock_filter {
        code: 0x15,
        jt: 0,
        jf,
        k,
    };
    let mut code = vec![statement(0x20, 0)];
    if let Some(option) = option {
        code.extend([
            equals(syscall as u32, 3),
            statement(0x20, 16),
            equals(option as u32, 1),
        ]);
    } else {
        code.push(equals(syscall as u32, 1));
    }
    code.extend([
        statement(0x06, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
        statement(0x06, libc::SECCOMP_RET_ALLOW),
    ]);
    // SAFETY: the hook passes initialized filter data to libc. It runs
    // only in the command subprocess before exec.
    unsafe {
        command.pre_exec(move || {
            let filter = code.as_ptr().cast_mut();
            let program = libc::sock_fprog {
                len: code.len() as u16,
                filter,
            };
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == -1
                || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[test]
fn direct_exec_and_active_preserve_output_exit_and_signals() {
    let scratch = Scratch::create();
    let root = &scratch.0;
    let build = cargo(root)
        .args(["test", "--no-run", "--offline"])
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", details(&build));
    let binary = harness(root);
    for test in ["tests::pure", "tests::explicit_exit", "tests::killed"] {
        let args = ["--exact", test, "--nocapture", "--include-ignored"];
        let plain = Command::new(&binary)
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        let mut active = Command::new(RUNNER);
        configure(&mut active, root, test);
        active.env("NEXTEST_RUN_ID", "direct-check");
        let observed = active.arg(&binary).args(args).output().unwrap();
        assert_eq!(plain.status, observed.status, "{}", details(&observed));
        assert_eq!(plain.stdout, observed.stdout);
        assert_eq!(plain.stderr, observed.stderr);
    }

    // Signal relay forwards SIGTERM to the running test cleanly.
    let mut command = Command::new(RUNNER);
    configure(&mut command, root, "tests::relay");
    command.env("LETO_TEST_CACHE", "replay");
    let mut child = command
        .arg(&binary)
        .args([
            "--exact",
            "tests::relay",
            "--nocapture",
            "--include-ignored",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("relay ready") {
        line.clear();
        assert_ne!(stdout.read_line(&mut line).unwrap(), 0);
    }
    // SAFETY: this deliberately signals our runner child only.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    drop(stdout);

    // Stdin forwarding works when bypassed or on replay miss.
    let output_with_input = |mut command: Command| {
        let mut child = command
            .args([
                "--exact",
                "tests::stdin",
                "--nocapture",
                "--include-ignored",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"stdin marker")
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let mut plain = Command::new(&binary);
    plain.current_dir(root);
    let mut replay = Command::new(RUNNER);
    configure(&mut replay, root, "tests::stdin");
    replay.env("LETO_TEST_CACHE", "replay").arg(&binary);
    let plain = output_with_input(plain);
    let replay = output_with_input(replay);
    assert!(plain.status.success());
    assert_eq!(plain.status, replay.status);
    assert_eq!(plain.stdout, replay.stdout);
    assert_eq!(plain.stderr, replay.stderr);

    // Bypass paths (off, unknown mode, list, no-nextest, non-test, bad-store active fallback).
    for (kind, args) in [
        ("off", vec!["--exact", "tests::pure", "--nocapture"]),
        ("unknown", vec!["--exact", "tests::pure", "--nocapture"]),
        ("list", vec!["--list", "--format", "terse", "--ignored"]),
        ("no-nextest", vec!["--exact", "tests::pure", "--nocapture"]),
        ("not-test", vec!["ordinary", "program"]),
        ("bad-store", vec!["--exact", "tests::pure", "--nocapture"]),
    ] {
        let executable = if kind == "not-test" {
            Path::new("/bin/echo")
        } else {
            &binary
        };
        let plain = Command::new(executable)
            .current_dir(root)
            .args(&args)
            .output()
            .unwrap();
        let mut command = Command::new(RUNNER);
        configure(&mut command, root, "tests::pure");
        match kind {
            "off" => {
                command.env("LETO_TEST_CACHE", "off");
            }
            "unknown" => {
                command.env("LETO_TEST_CACHE", "shadow");
            }
            "no-nextest" => {
                command
                    .env_remove("NEXTEST_BINARY_ID")
                    .env_remove("NEXTEST_TEST_NAME");
            }
            "bad-store" => {
                command
                    .env("LETO_TEST_CACHE", "active")
                    .env("LETO_TEST_CACHE_DIR", root.join("fixture.txt"))
                    .env("HOME", root);
            }
            _ => {}
        }
        let observed = command.arg(executable).args(args).output().unwrap();
        assert_eq!(
            plain.status,
            observed.status,
            "{kind}: {}",
            details(&observed)
        );
        assert_eq!(plain.stdout, observed.stdout, "{kind}");
        if kind == "unknown" || kind == "bad-store" {
            assert!(
                String::from_utf8_lossy(&observed.stderr).contains("leto test cache:"),
                "{kind}: {}",
                details(&observed)
            );
        } else {
            assert_eq!(plain.stderr, observed.stderr, "{kind}");
        }
    }

    // Gate mode fails closed when its log store cannot be opened.
    let mut bad_gate = stage_command(root, &binary, "tests::pure", "gate", "bad-store");
    bad_gate.env("LETO_TEST_CACHE_DIR", root.join("fixture.txt"));
    let out = bad_gate.output().unwrap();
    assert_eq!(out.status.code(), Some(125), "{}", details(&out));
}

#[test]
fn keyed_env_values_never_reach_records_errors_or_reports() {
    let scratch = Scratch::create();
    let root = &scratch.0;
    let build = cargo(root)
        .args(["test", "--no-run", "--offline"])
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", details(&build));
    let binary = harness(root);
    let canaries = ["AKIAcanary7f3e9d2b", "alchemy-canary-51c0ffee"];
    let secret_test = "tests::prints_keyed_values";
    let run = |mode, secret: &str, id| {
        stage_command(root, &binary, secret_test, mode, id)
            .env("LETO_TEST_CACHE_ENV", "AWS_*,ALCHEMY_*")
            .env("AWS_SECRET_ACCESS_KEY", secret)
            .env("ALCHEMY_API_KEY", canaries[1])
            .output()
            .unwrap()
    };
    let stored = run("active", canaries[0], "secrets-1");
    assert!(stored.status.success(), "{}", details(&stored));
    assert_eq!(
        stage_records(root).last().unwrap()["cache"]["action"],
        "stored"
    );
    let replay = run("replay", canaries[0], "secrets-2");
    assert!(replay.status.success(), "{}", details(&replay));
    assert_eq!(
        stage_records(root).last().unwrap()["cache"]["action"],
        "replayed"
    );
    assert_eq!(replay.stdout, stored.stdout);
    assert_eq!(replay.stderr, stored.stderr);

    let second = run("gate", "AKIAsecond-value-0000", "secrets-3");
    assert!(second.status.success(), "{}", details(&second));
    let rows = stage_records(root);
    assert_ne!(rows[0]["key"], rows.last().unwrap()["key"]);

    let report = Command::new("python3")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("report.py"))
        .arg("--store")
        .arg(root.join("stage1"))
        .arg("--output")
        .arg(root.join("report"))
        .output()
        .unwrap();
    assert!(report.status.success(), "{}", details(&report));

    let mut checked = 0;
    for path in files_under(&root.join("report"))
        .into_iter()
        .chain(files_under(&root.join("stage1")))
    {
        let content = fs::read(&path).unwrap();
        for canary in canaries.iter().chain(&["AKIAsecond-value-0000"]) {
            assert!(
                !content
                    .windows(canary.len())
                    .any(|w| w == canary.as_bytes()),
                "{canary} leaked into {}",
                path.display()
            );
        }
        checked += 1;
    }
    assert!(
        checked >= 4,
        "only {checked} store and report files checked"
    );
}

#[test]
fn stage_one_stores_replays_expires_and_quarantines() {
    let scratch = Scratch::create();
    let root = &scratch.0;
    let build = cargo(root)
        .args(["test", "--no-run", "--offline"])
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", details(&build));
    let binary = harness(root);
    let run = |test, mode, id| {
        stage_command(root, &binary, test, mode, id)
            .output()
            .unwrap()
    };
    let pure = "tests::pure";

    // Replay on a cold store creates no digests, closures, entries, or quarantine files.
    let miss = run(pure, "replay", "empty");
    assert!(miss.status.success(), "{}", details(&miss));
    let last = || stage_records(root).pop().unwrap();
    assert_eq!(last()["cache"]["action"], "miss");
    assert!(!root.join("stage1/closures").exists());
    assert!(!root.join("stage1/digests").exists());
    assert!(!root.join("stage1/quarantine").exists());
    assert!(!stage_entry(root, &last()).exists());

    // Active mode stores pure passes and replays them immediately without MIN_VERIFIED=20.
    let stored = run(pure, "active", "fill");
    assert!(stored.status.success(), "{}", details(&stored));
    assert_eq!(last()["cache"]["mode"], "active");
    assert_eq!(last()["cache"]["action"], "stored", "{}", last());
    let path = stage_entry(root, &last());
    let saved = fs::read(&path).unwrap();
    assert_eq!(last()["observer"]["denied"], false);

    let replay = run(pure, "replay", "read");
    assert!(replay.status.success(), "{}", details(&replay));
    assert_eq!(replay.stdout, stored.stdout);
    assert_eq!(replay.stderr, stored.stderr);
    assert_eq!(last()["cache"]["action"], "replayed");
    assert_eq!(fs::read(&path).unwrap(), saved);

    // Gate mode verifies the first hits and confirms parity.
    let verified = run(pure, "gate", "verify");
    assert!(verified.status.success(), "{}", details(&verified));
    assert_eq!(last()["cache"]["verification"], "matched");

    // Expired entries are ignored.
    fs::File::open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86_400))
        .unwrap();
    assert!(run(pure, "replay", "expired").status.success());
    assert_eq!(last()["cache"]["action"], "miss");
    assert_eq!(fs::read(&path).unwrap(), saved);

    // Impure classes (files, network, exec, swallowed denial, writes, metadata-only, ancestor listing) stay impure.
    for test in [
        "tests::files",
        "tests::network",
        "tests::exec",
        "tests::swallowed_denial",
        "tests::other",
        "tests::sysfs_volatile",
        "tests::ancestor_listing",
    ] {
        let impure = run(test, "active", "fill");
        assert!(impure.status.success(), "{}", details(&impure));
        let row = last();
        assert_eq!(row["cache"]["action"], "impure", "{test}: {row}");
        let expected_reason = row["observer"]["reason"]
            .as_str()
            .or_else(|| row["observer"]["class"].as_str())
            .unwrap()
            .to_owned();
        let marker: Value =
            serde_json::from_str(&fs::read_to_string(stage_entry(root, &row)).unwrap()).unwrap();
        assert_eq!(marker["status"], "impure");
        assert_eq!(marker["reason"], expected_reason);
        let replay = run(test, "replay", "read");
        assert!(replay.status.success(), "{}", details(&replay));
        let rerun = last();
        assert_eq!(rerun["cache"]["action"], "impure");
        assert_eq!(rerun["observer"]["skipped"], "known-impure", "{rerun}");
        assert_eq!(rerun["observer"]["reason"], expected_reason, "{rerun}");
    }

    assert!(run("tests::metadata_only", "gate", "fill").status.success());
    assert_eq!(last()["cache"]["action"], "impure", "{}", last());
    assert_eq!(last()["observer"]["class"], "files");
    assert_eq!(last()["observer"]["denied"], false);
    assert!(stage_entry(root, &last()).exists());

    // Private temp + env isolation.
    let temp = stage_command(root, &binary, "tests::private_temp", "active", "fill")
        .env("TOY_UNKEYED", "never inherited")
        .output()
        .unwrap();
    assert!(temp.status.success(), "{}", details(&temp));
    assert_eq!(last()["cache"]["action"], "stored", "{}", last());

    // Failing tests are never cached.
    let failure = run("tests::explicit_exit", "active", "fill");
    assert_eq!(failure.status.code(), Some(37), "{}", details(&failure));
    assert!(
        failure
            .stdout
            .windows(b"exit stdout".len())
            .any(|w| w == b"exit stdout")
    );
    assert!(!stage_entry(root, &last()).exists());

    // Verification mismatch atomically quarantines and fails same-run retries in both gate and active.
    let test = "tests::verification";
    assert!(run(test, "gate", "fill").status.success());
    assert_eq!(last()["cache"]["action"], "stored", "{}", last());
    let path = stage_entry(root, &last());
    let mismatch = stage_command(root, &binary, test, "gate", "mismatch")
        .env("TOY_UNKEYED", "uncached output")
        .output()
        .unwrap();
    assert_eq!(mismatch.status.code(), Some(125), "{}", details(&mismatch));
    assert!(details(&mismatch).contains("verification failed"));
    assert_eq!(last()["cache"]["verification"], "mismatch");
    assert_eq!(last()["cache"]["quarantined"], true);
    assert!(!path.exists());
    let quarantined_entries: Vec<_> = files_under(&root.join("stage1/quarantine"))
        .into_iter()
        .filter(|p| p.file_name().is_some_and(|n| n != ".lock"))
        .collect();
    assert_eq!(quarantined_entries.len(), 1);

    for mode in ["gate", "active"] {
        let retry = stage_command(root, &binary, test, mode, "mismatch")
            .env("NEXTEST_ATTEMPT", "2")
            .output()
            .unwrap();
        assert_eq!(
            retry.status.code(),
            Some(125),
            "{mode}: {}",
            details(&retry)
        );
    }
    for mode in ["replay", "gate", "active"] {
        assert!(run(test, mode, "different-run").status.success());
        assert_eq!(last()["cache"]["action"], "quarantined");
        assert!(!path.exists());
    }

    let test = "tests::verification_signal";
    assert!(run(test, "gate", "fill").status.success());
    assert_eq!(last()["cache"]["action"], "stored");
    let signaled = stage_command(root, &binary, test, "gate", "signaled")
        .env("TOY_UNKEYED", "terminate")
        .output()
        .unwrap();
    assert_eq!(signaled.status.code(), Some(125), "{}", details(&signaled));
    assert_eq!(last()["cache"]["verification"], "mismatch");
    assert_eq!(last()["cache"]["quarantined"], true);
}

#[test]
fn pure_sysfs_topology_dev_null_memfd_and_seeded_home_cache_and_replay() {
    let scratch = Scratch::create();
    let root = &scratch.0;
    let build = cargo(root)
        .args(["test", "--no-run", "--offline"])
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", details(&build));
    let binary = harness(root);
    let last = || stage_records(root).pop().unwrap();

    for test in [
        "tests::sysfs_topology",
        "tests::dev_null_write",
        "tests::owned_memfd",
        "tests::ancestor_lookups",
        "tests::ancestor_dir_open_walk",
    ] {
        let stored = stage_command(root, &binary, test, "active", "store")
            .output()
            .unwrap();
        assert!(stored.status.success(), "{test}: {}", details(&stored));
        assert_eq!(last()["cache"]["action"], "stored", "{test}: {}", last());

        let replayed = stage_command(root, &binary, test, "replay", "hit")
            .output()
            .unwrap();
        assert!(replayed.status.success(), "{test}: {}", details(&replayed));
        let row = last();
        assert_eq!(row["cache"]["action"], "replayed", "{test}: {row}");
        assert_eq!(row["observer"]["skipped"], "replayed", "{test}: {row}");
        assert_eq!(replayed.stdout, stored.stdout);
        assert_eq!(replayed.stderr, stored.stderr);

        let verified = stage_command(root, &binary, test, "gate", "verify")
            .output()
            .unwrap();
        assert!(verified.status.success(), "{test}: {}", details(&verified));
        assert_eq!(
            last()["cache"]["verification"],
            "matched",
            "{test}: {}",
            last()
        );
    }

    // Seeded HOME + alias: two distinct ephemeral directories with identical seed contents
    // share the same key, store as pure, replay, and invalidate on seed change.
    let home_a = root.join("ephemeral-home-a");
    let home_b = root.join("ephemeral-home-b");
    for home in [&home_a, &home_b] {
        fs::create_dir_all(home.join("data")).unwrap();
        fs::write(home.join("data/cfg.json"), "{\"v\":1}").unwrap();
    }
    let run_seeded = |home: &Path, mode: &str, id: &str| {
        stage_command(root, &binary, "tests::seeded_home", mode, id)
            .env("HOME", home)
            .env("MARKETS_FIXTURE_HOME", home)
            .env("LETO_TEST_CACHE_SEED_HOME", home)
            .env("LETO_TEST_CACHE_HOME_ALIASES", "MARKETS_FIXTURE_HOME")
            .output()
            .unwrap()
    };
    let stored = run_seeded(&home_a, "active", "seed-1");
    assert!(stored.status.success(), "{}", details(&stored));
    assert_eq!(last()["cache"]["action"], "stored", "{}", last());
    let key_a = last()["key"].as_str().unwrap().to_owned();

    let replayed = run_seeded(&home_b, "replay", "seed-2");
    assert!(replayed.status.success(), "{}", details(&replayed));
    assert_eq!(last()["cache"]["action"], "replayed", "{}", last());
    assert_eq!(last()["key"].as_str().unwrap(), key_a);
    assert_eq!(replayed.stdout, stored.stdout);

    // Gate verification runs plain with a materialized copy (never mutating home_b) and matches bit-for-bit.
    let verified = run_seeded(&home_b, "gate", "seed-verify");
    assert!(verified.status.success(), "{}", details(&verified));
    assert_eq!(last()["cache"]["verification"], "matched", "{}", last());
    assert!(
        !home_b.join("data/output.txt").exists(),
        "verification must not mutate SEED_HOME"
    );

    // Changing seed content invalidates the key.
    fs::write(home_b.join("data/cfg.json"), "{\"v\":2}").unwrap();
    let changed = run_seeded(&home_b, "active", "seed-3");
    assert!(changed.status.success(), "{}", details(&changed));
    assert_eq!(last()["cache"]["action"], "stored", "{}", last());
    assert_ne!(last()["key"].as_str().unwrap(), key_a);

    // Mismatched HOME/alias vs LETO_TEST_CACHE_SEED_HOME fails closed (bypassed).
    let mismatch_env = stage_command(root, &binary, "tests::pure", "active", "seed-bad")
        .env("HOME", &home_a)
        .env("MARKETS_FIXTURE_HOME", &home_b)
        .env("LETO_TEST_CACHE_SEED_HOME", &home_a)
        .env("LETO_TEST_CACHE_HOME_ALIASES", "MARKETS_FIXTURE_HOME")
        .output()
        .unwrap();
    assert!(mismatch_env.status.success(), "{}", details(&mismatch_env));
    assert!(details(&mismatch_env).contains("LETO_TEST_CACHE_HOME_ALIASES"));
    assert_eq!(last()["cache"]["action"], "bypassed", "{}", last());
}

#[test]
fn cpu_affinity_changes_cache_key() {
    let scratch = Scratch::create();
    let root = &scratch.0;
    let build = cargo(root)
        .args(["test", "--no-run", "--offline"])
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", details(&build));
    let binary = harness(root);

    let pinned = |cpu: usize, run_id: &str| {
        let mut cmd = stage_command(root, &binary, "tests::pure", "active", run_id);
        // SAFETY: sets CPU affinity for this child process only before exec.
        unsafe {
            cmd.pre_exec(move || {
                let mut set: libc::cpu_set_t = std::mem::zeroed();
                libc::CPU_ZERO(&mut set);
                libc::CPU_SET(cpu, &mut set);
                if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.output().unwrap()
    };
    let out0 = pinned(0, "aff-0");
    if !out0.status.success() {
        eprintln!("SKIP: sched_setaffinity(cpu 0) unavailable");
        return;
    }
    let key0 = stage_records(root).pop().unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let out1 = pinned(1, "aff-1");
    if !out1.status.success() {
        eprintln!("SKIP: sched_setaffinity(cpu 1) unavailable");
        return;
    }
    let key1 = stage_records(root).pop().unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(
        key0, key1,
        "distinct CPU affinity masks must yield distinct keys"
    );
}

#[test]
fn nextest_active_gate_and_replay_use_the_real_target_runner() {
    let scratch = Scratch::create();
    let root = &scratch.0;
    let available = cargo(root).args(["nextest", "--version"]).output().unwrap();
    if !available.status.success() {
        eprintln!("SKIP: cargo-nextest is unavailable");
        return;
    }
    let list = cargo(root)
        .env(RUNNER_ENV, RUNNER)
        .env("LETO_TEST_CACHE", "active")
        .env("LETO_TEST_CACHE_DIR", root.join("stage1"))
        .args(["nextest", "list", "--message-format", "json", "--offline"])
        .output()
        .unwrap();
    assert!(list.status.success(), "{}", details(&list));
    assert!(!root.join("stage1").exists());

    for (mode, action) in [
        ("active", "stored"),
        ("replay", "replayed"),
        ("gate", "verified"),
    ] {
        let output = cargo(root)
            .env(RUNNER_ENV, RUNNER)
            .env("LETO_TEST_CACHE", mode)
            .env("LETO_TEST_CACHE_DIR", root.join("stage1"))
            .args([
                "nextest",
                "run",
                "--offline",
                "--profile",
                "shadow",
                "-E",
                "test(=tests::pure)",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", details(&output));
        let row = stage_records(root).pop().unwrap();
        assert_eq!(
            row["cache"]["action"],
            action,
            "{row}\n{}",
            details(&output)
        );
    }
}

#[test]
fn unavailable_sandbox_or_ld_preload_refuses_to_store_and_replay_still_works() {
    let scratch = Scratch::create();
    let root = &scratch.0;
    let build = cargo(root)
        .args(["test", "--no-run", "--offline"])
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", details(&build));
    let binary = harness(root);
    let test = "tests::pure";

    for (syscall, option) in [
        (libc::SYS_landlock_create_ruleset, None),
        (libc::SYS_ptrace, None),
        (libc::SYS_prctl, Some(libc::PR_SET_SECCOMP)),
    ] {
        let mut cmd = stage_command(root, &binary, test, "active", "unavail");
        reject_syscall(&mut cmd, syscall, option);
        let unavailable = cmd.output().unwrap();
        assert!(unavailable.status.success(), "{}", details(&unavailable));
        let row = stage_records(root).pop().unwrap();
        assert_eq!(row["cache"]["action"], "unavailable", "{row}");
        assert!(!stage_entry(root, &row).exists());
    }

    let saved = stage_command(root, &binary, test, "active", "landlock")
        .output()
        .unwrap();
    assert!(saved.status.success(), "{}", details(&saved));
    assert_eq!(
        stage_records(root).pop().unwrap()["cache"]["action"],
        "stored"
    );
    let mut replay = stage_command(root, &binary, test, "replay", "no-landlock");
    reject_syscall(&mut replay, libc::SYS_landlock_create_ruleset, None);
    let replayed = replay.output().unwrap();
    assert_eq!(
        stage_records(root).pop().unwrap()["cache"]["action"],
        "replayed"
    );
    assert_eq!(replayed.stdout, saved.stdout);
    assert_eq!(replayed.stderr, saved.stderr);

    // LD_PRELOAD is rejected cleanly in active/gate modes and runs the test uncached.
    let shim_src = root.join("shim.c");
    let shim_so = root.join("shim.so");
    fs::write(&shim_src, "int leto_dummy(void) { return 0; }\n").unwrap();
    let cc = Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .arg(&shim_so)
        .arg(&shim_src)
        .output()
        .unwrap();
    assert!(cc.status.success(), "{}", details(&cc));
    let preload = stage_command(root, &binary, test, "active", "with-preload")
        .env("LD_PRELOAD", &shim_so)
        .output()
        .unwrap();
    assert!(preload.status.success(), "{}", details(&preload));
    assert!(details(&preload).contains("LD_PRELOAD"));
    assert_eq!(
        stage_records(root).pop().unwrap()["cache"]["action"],
        "bypassed"
    );
}
