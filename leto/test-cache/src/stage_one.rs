use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::observer::Rules;
use crate::process::{self, Capture};
use crate::results::{Entry, OUTPUT_LIMIT, Store, Streams, test_identity};
use crate::{RunRecord, checkout, key, sandbox, store};

const VERIFICATION_FAILED: i32 = 125 << 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Active,
    Replay,
    Gate,
}

impl Mode {
    pub fn selected() -> Result<Option<Self>, String> {
        match env::var("LETO_TEST_CACHE") {
            Err(env::VarError::NotPresent) => Ok(Some(Self::Active)),
            Ok(value) => match value.as_str() {
                "" | "active" | "on" => Ok(Some(Self::Active)),
                "replay" => Ok(Some(Self::Replay)),
                "gate" => Ok(Some(Self::Gate)),
                "off" => Ok(None),
                other => Err(format!("unsupported LETO_TEST_CACHE mode {other:?}")),
            },
            Err(env::VarError::NotUnicode(_)) => {
                Err("LETO_TEST_CACHE must be valid UTF-8".to_owned())
            }
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Replay => "replay",
            Self::Gate => "gate",
        }
    }

    pub fn writes_store(self) -> bool {
        matches!(self, Self::Active | Self::Gate)
    }

    pub fn verifies_hits(self) -> bool {
        matches!(self, Self::Active | Self::Gate)
    }

    fn strict_log(self) -> bool {
        self == Self::Gate
    }
}

pub fn run(
    command: &mut Option<Command>,
    binary: &Path,
    args: &[OsString],
    test: &OsStr,
    mode: Mode,
    start: Instant,
) -> io::Result<i32> {
    let root = require_gate_log(command, mode, store::root())?;
    let now = store::clock();
    let checkout = checkout()?;
    let project = env::var_os("LETO_TEST_CACHE_PROJECT")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| checkout.file_name().unwrap_or_default().to_owned());
    let binary_id = env::var_os("NEXTEST_BINARY_ID").unwrap_or_default();
    let run_id = env::var_os("NEXTEST_RUN_ID")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("runner:{}", std::process::id()).into());
    let identity = test_identity(&project, &binary_id, test);
    let mut cache = Run {
        mode,
        action: "bypassed",
        observer: json!("unavailable"),
        verification: None,
        quarantined: false,
        binary,
        args,
        test,
        checkout: &checkout,
        run_id: &run_id,
    };
    let file = require_gate_log(
        command,
        mode,
        store::log_file(&root, "runs", &store::day(now.as_secs())),
    )?;

    let precheck_store = Store {
        root: &root,
        key: blake3::hash(b"unkeyed"),
        identity,
    };
    let child_start = Instant::now();
    // Check same-run verification failures before eligibility or key building so
    // retries cannot bypass an earlier verification mismatch in the same run.
    let precheck_failed = if mode.verifies_hits() {
        match precheck_store.failed_verification(&run_id) {
            Ok(failed) => Ok(failed),
            Err(error) if mode.strict_log() => {
                command.take();
                return Err(error);
            }
            Err(error) => {
                cache.diagnostic(&error);
                Err(error)
            }
        }
    } else {
        Ok(false)
    };

    let mut keys = None;
    let status = match precheck_failed {
        Ok(true) => {
            cache.action = "quarantined";
            cache.quarantined = true;
            cache.observer = json!({"skipped": "quarantined"});
            cache.verification_error("a previous attempt in this run failed verification");
            VERIFICATION_FAILED
        }
        Err(_) => {
            // Fail closed on quarantine read errors in active mode: run plain uncached.
            cache.action = "unavailable";
            plain(command)?
        }
        Ok(false) => {
            let eligible = first_attempt()
                && !env::var_os("LLVM_PROFILE_FILE").is_some_and(|value| !value.is_empty())
                && binary.as_os_str().as_bytes().contains(&b'/');
            if eligible {
                match key::stage_one(&root, binary, args, &checkout, now, mode.writes_store()) {
                    Ok(built) => keys = Some(built),
                    Err(error) => {
                        cache.diagnostic(&error);
                        cache.observer = json!({"skipped": "key-error"});
                    }
                }
            } else {
                cache.observer = json!({"skipped": "bypassed"});
            }
            let results = Store {
                root: &root,
                key: keys
                    .as_ref()
                    .map_or_else(|| blake3::hash(b"unkeyed"), |(id, _)| id.key),
                identity,
            };
            if let Some((id, stage)) = &keys {
                match cache.run(command, &results, id, stage) {
                    Err(error) if command.is_some() => {
                        cache.action = "unavailable";
                        cache.observer = json!("unavailable");
                        cache.diagnostic(&error);
                        plain(command)?
                    }
                    result => result?,
                }
            } else {
                plain(command)?
            }
        }
    };

    let record = RunRecord {
        file,
        now,
        binary,
        test,
        checkout: &checkout,
    };
    let cache_event = json!({
        "mode": mode.name(), "action": cache.action, "verification": cache.verification,
        "quarantined": cache.quarantined, "keyed": keys.is_some(),
    });
    let (key_hash, digest, mtime) = keys.as_ref().map_or_else(
        || (blake3::hash(b"unkeyed"), blake3::hash(b"unkeyed"), (0, 0)),
        |(id, _)| (id.key, id.binary_digest, id.mtime),
    );
    let write_result = record.write(
        key_hash,
        digest,
        mtime,
        status,
        child_start.duration_since(start),
        child_start.elapsed(),
        cache.observer.take(),
        cache_event,
    );
    if let Err(error) = write_result {
        if mode.strict_log() {
            return Err(error);
        }
        cache.diagnostic(&error);
    }
    Ok(status)
}

fn require_gate_log<T>(
    command: &mut Option<Command>,
    mode: Mode,
    value: io::Result<T>,
) -> io::Result<T> {
    value.inspect_err(|_| {
        if mode.strict_log() {
            command.take();
        }
    })
}

fn first_attempt() -> bool {
    env::var("NEXTEST_ATTEMPT").as_deref() == Ok("1")
        && matches!(
            env::var("NEXTEST_TOTAL_ATTEMPTS").as_deref(),
            Err(env::VarError::NotPresent) | Ok("1")
        )
        && matches!(
            env::var("NEXTEST_STRESS_CURRENT").as_deref(),
            Err(_) | Ok("" | "none")
        )
}

struct Run<'a> {
    mode: Mode,
    action: &'static str,
    observer: Value,
    verification: Option<&'static str>,
    quarantined: bool,
    binary: &'a Path,
    args: &'a [OsString],
    test: &'a OsStr,
    checkout: &'a Path,
    run_id: &'a OsStr,
}

impl Run<'_> {
    fn diagnostic(&self, reason: &io::Error) {
        eprintln!(
            "leto test cache {} for {:?}: {reason}",
            self.mode.name(),
            self.test
        );
    }

    fn verification_error(&self, reason: &str) {
        eprintln!(
            "leto test cache verification failed for {:?}: {reason}",
            self.test
        );
    }

    fn run(
        &mut self,
        command: &mut Option<Command>,
        store: &Store<'_>,
        id: &key::Identity,
        stage: &key::StageOne,
    ) -> io::Result<i32> {
        if store.quarantined()? {
            self.action = "quarantined";
            self.quarantined = true;
            self.observer = json!({"skipped": "quarantined"});
            return plain(command);
        }
        match store.lookup(&stage.output_key)? {
            Some(Entry::Impure(reason)) => {
                self.action = "impure";
                self.observer = json!({"skipped": "known-impure", "reason": reason});
                return plain(command);
            }
            Some(Entry::Pass(streams)) if stage.unchanged() && !store.quarantined()? => {
                if self.mode.verifies_hits() && store.verify_hit(self.run_id, self.mode)? {
                    return self.verify(command, store, stage, &streams);
                }
                command.take();
                emit(&streams)?;
                self.action = "replayed";
                self.observer = json!({"skipped": "replayed"});
                return Ok(0);
            }
            _ => {}
        }

        self.action = "miss";
        if !self.mode.writes_store() {
            self.observer = json!({"skipped": "replay-miss"});
            return plain(command);
        }
        let Some((capture, status)) = self.sandbox(command, store.root, id, stage)? else {
            self.action = "unavailable";
            return plain(command);
        };
        if let Some(signal) = process::interrupted() {
            return Ok(signal);
        }

        let clean =
            status == 0 && self.observer["class"] == "pure" && self.observer["denied"] == false;
        if clean {
            let duration = self.sandbox_duration();
            if stage.unchanged()
                && let Some(streams) = capture.output(OUTPUT_LIMIT)?
                && self.save(store, &Entry::Pass(streams), id, stage, duration)
            {
                self.action = "stored";
            }
            capture.emit()?;
            return Ok(status);
        }

        let observer_missing = !self.observer.is_object();
        self.action = if observer_missing {
            "unavailable"
        } else {
            "impure"
        };
        let duration = self.sandbox_duration();
        let _seed_temp = self.prepare_plain_seed(command, store.root, stage.seed_home.as_ref())?;
        let actual = plain(command)?;
        if !observer_missing
            && actual == 0
            && process::interrupted().is_none()
            && stage.unchanged()
            && self.observer["started"] == true
        {
            let reason = self.observer["reason"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| match self.observer["class"].as_str() {
                    Some("pure") if status != 0 => Some("sandboxed test failed".to_owned()),
                    other => other.map(str::to_owned),
                });
            self.save(store, &Entry::Impure(reason), id, stage, duration);
        }
        Ok(actual)
    }

    fn sandbox(
        &mut self,
        command: &mut Option<Command>,
        root: &Path,
        id: &key::Identity,
        stage: &key::StageOne,
    ) -> io::Result<Option<(Capture, i32)>> {
        let setup = || {
            sandbox::check_abi()?;
            Ok::<_, io::Error>((sandbox::Temp::new(root)?, Capture::new()?))
        };
        let (temp, capture) = match setup() {
            Ok(files) => files,
            Err(error) => {
                self.diagnostic(&error);
                self.observer = json!({"reason": error.to_string()});
                return Ok(None);
            }
        };
        let launch = sandbox::Launch::new(
            self.binary,
            self.args,
            stage.environment.clone(),
            &temp.0,
            stage.seed_home.as_ref(),
            &capture,
        )?;
        let rules = Rules {
            checkout: self.checkout.to_owned(),
            temp: temp.0.clone(),
            binary: self.binary.to_owned(),
            libraries: id.libraries.clone(),
            sysfs_files: stage.topology.sysfs_files.iter().cloned().collect(),
            sysfs_dirs: stage.topology.sysfs_dirs.iter().cloned().collect(),
            sysfs_lookups: stage.topology.sysfs_lookups.clone(),
            absent_sysfs: stage.topology.absent_sysfs.clone(),
        };
        let start = Instant::now();
        let Some((status, evidence)) = process::run_sandbox(command, rules, &launch)? else {
            let reason = "could not apply Landlock, seccomp or the observer";
            self.diagnostic(&io::Error::other(reason));
            self.observer = json!({"reason": reason});
            return Ok(None);
        };
        // Preserve the "unavailable" sentinel when the observer dropped evidence so the
        // caller classifies it as unavailable rather than persisting a false impure marker.
        if evidence.is_object() {
            // Observation paths may themselves contain the value of an environment variable.
            self.observer = json!({
                "class": evidence["class"], "denied": evidence["denied"],
                "reason": evidence["reason"], "started": evidence["started"],
                "duration_ns": start.elapsed().as_nanos() as u64,
            });
        } else {
            self.observer = json!("unavailable");
        }
        Ok(Some((capture, status)))
    }

    fn sandbox_duration(&self) -> Duration {
        Duration::from_nanos(self.observer["duration_ns"].as_u64().unwrap_or_default())
    }

    fn save(
        &self,
        store: &Store<'_>,
        entry: &Entry,
        id: &key::Identity,
        stage: &key::StageOne,
        duration: Duration,
    ) -> bool {
        match store.save(entry, &stage.output_key, id.binary_digest, duration) {
            Ok(saved) => saved,
            Err(error) => {
                self.diagnostic(&error);
                false
            }
        }
    }

    fn prepare_plain_seed(
        &self,
        command: &mut Option<Command>,
        root: &Path,
        seed_home: Option<&key::SeedHome>,
    ) -> io::Result<Option<sandbox::Temp>> {
        let mut cmd = command.take().unwrap_or_else(|| self.command());
        let temp = if let Some(seed) = seed_home {
            let temp = sandbox::Temp::new(root)?;
            let home = temp.0.join("home");
            seed.materialize(&home)?;
            cmd.env("HOME", &home);
            for alias in &seed.aliases {
                cmd.env(alias, &home);
            }
            Some(temp)
        } else {
            None
        };
        *command = Some(cmd);
        Ok(temp)
    }

    fn verify(
        &mut self,
        command: &mut Option<Command>,
        store: &Store<'_>,
        stage: &key::StageOne,
        expected: &Streams,
    ) -> io::Result<i32> {
        self.observer = json!({"skipped": "verified"});
        let _seed_temp = self.prepare_plain_seed(command, store.root, stage.seed_home.as_ref())?;
        let capture = Capture::new()?;
        capture.command(command.as_mut().unwrap())?;
        let status = plain(command)?;
        if let Some(signal) = process::interrupted() {
            self.verification = Some("cancelled");
            capture.emit()?;
            return Ok(signal);
        }
        let matches = status == 0
            && capture
                .output(OUTPUT_LIMIT)?
                .is_some_and(|(stdout, stderr)| {
                    same_stdout(&stdout, &expected.0) && same_stderr(&stderr, &expected.1)
                });
        if matches {
            capture.emit()?;
            self.action = "verified";
            self.verification = Some("matched");
            return Ok(0);
        }

        // In active mode, if the uncached test genuinely passed (exit 0) and only
        // its stdout/stderr varied (e.g. timing telemetry), quarantine it for 30 days
        // so it is never replayed again without failing the developer's passing run.
        // Any exit-status/signal mismatch, or any mismatch in gate mode, fails closed (125).
        let fail_run = self.mode == Mode::Gate || status != 0;
        self.action = "quarantined";
        self.verification = Some(if fail_run {
            "mismatch"
        } else {
            "output_mismatch"
        });
        self.quarantined = true;
        match store.quarantine(self.run_id, fail_run) {
            Ok(()) if fail_run => {
                self.verification_error("uncached exit status or output changed; test quarantined")
            }
            Ok(()) => {}
            Err(error) => {
                if fail_run {
                    self.verification_error("uncached exit status or output changed");
                }
                self.diagnostic(&error);
                self.quarantined = false;
            }
        }
        if let Err(error) = capture.emit() {
            self.diagnostic(&error);
        }
        Ok(if fail_run { VERIFICATION_FAILED } else { 0 })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(self.binary);
        command.args(self.args);
        command
    }
}

fn plain(command: &mut Option<Command>) -> io::Result<i32> {
    process::run_plain(command).map(|status| process::interrupted().unwrap_or(status))
}

fn emit((stdout, stderr): &Streams) -> io::Result<()> {
    io::stdout().lock().write_all(stdout)?;
    io::stderr().lock().write_all(stderr)
}

fn same_stdout(actual: &[u8], expected: &[u8]) -> bool {
    // Libtest includes the measured wall time in its final summary line.
    fn without_libtest_time(stdout: &[u8]) -> Option<(&[u8], &[u8])> {
        if !stdout.starts_with(b"\nrunning 1 test\n") {
            return None;
        }
        let prefix = b"\ntest result: ok. ";
        let summary = stdout
            .windows(prefix.len())
            .rposition(|window| window == prefix)?;
        let mut start = summary + prefix.len();
        for label in [
            b" passed; ".as_slice(),
            b" failed; ",
            b" ignored; ",
            b" measured; ",
            b" filtered out; finished in ",
        ] {
            let digits = stdout[start..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if digits == 0 || !stdout[start + digits..].starts_with(label) {
                return None;
            }
            start += digits + label.len();
        }
        let end = stdout[start..].iter().position(|&byte| byte == b's')? + start;
        let time = &stdout[start..end];
        let (seconds, hundredths) = time.split_at(time.iter().position(|&byte| byte == b'.')?);
        if seconds.is_empty()
            || !seconds.iter().all(u8::is_ascii_digit)
            || hundredths.len() != 3
            || !hundredths[1..].iter().all(u8::is_ascii_digit)
            || !matches!(&stdout[end..], b"s\n" | b"s\n\n")
        {
            return None;
        }
        Some((&stdout[..start], &stdout[end..]))
    }
    actual == expected
        || without_libtest_time(actual)
            .zip(without_libtest_time(expected))
            .is_some_and(|(actual, expected)| actual == expected)
}

fn same_stderr(actual: &[u8], expected: &[u8]) -> bool {
    // Rust's default panic hook prints the OS thread ID (`thread 'name' (12345) panicked at ...`)
    // in `#[should_panic]` and `catch_unwind` tests. Normalize only that parenthesized TID.
    fn normalize_panic_tids(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        for line in bytes.split_inclusive(|&b| b == b'\n') {
            if let Some(rest) = line.strip_prefix(b"thread '")
                && let Some(end_name) = rest.windows(3).position(|w| w == b"' (")
            {
                let tid_start = 8 + end_name + 3;
                let digits = line[tid_start..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if digits > 0 && line[tid_start + digits..].starts_with(b") panicked at ") {
                    out.extend_from_slice(&line[..tid_start]);
                    out.extend_from_slice(b"tid");
                    out.extend_from_slice(&line[tid_start + digits..]);
                    continue;
                }
            }
            out.extend_from_slice(line);
        }
        out
    }
    actual == expected || normalize_panic_tids(actual) == normalize_panic_tids(expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_stderr_normalizes_rust_panic_thread_ids_only() {
        let a = b"thread 'worker-0' (12345) panicked at src/lib.rs:10:5:\nboom\n";
        let b = b"thread 'worker-0' (987654) panicked at src/lib.rs:10:5:\nboom\n";
        let diff_msg = b"thread 'worker-0' (987654) panicked at src/lib.rs:10:5:\ndifferent\n";
        let diff_name = b"thread 'worker-1' (987654) panicked at src/lib.rs:10:5:\nboom\n";
        assert!(same_stderr(a, b));
        assert!(!same_stderr(a, diff_msg));
        assert!(!same_stderr(a, diff_name));
    }
}
