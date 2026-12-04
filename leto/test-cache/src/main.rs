mod key;
mod observer;
mod process;
mod results;
mod sandbox;
mod stage_one;
mod store;

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::json;

fn main() {
    let mut cli = env::args_os().skip(1);
    let Some(binary) = cli.next() else {
        eprintln!("usage: leto-test-runner <test-binary> [args...]");
        std::process::exit(2);
    };
    let args: Vec<_> = cli.collect();
    let mut command = Some(Command::new(&binary));
    command.as_mut().unwrap().args(&args);
    let Some(test) = test_name(&args) else {
        process::exec(command.take().unwrap())
    };
    let mode = match stage_one::Mode::selected() {
        Ok(Some(mode)) => mode,
        Ok(None) => process::exec(command.take().unwrap()),
        Err(message) => {
            eprintln!("leto test cache: {message}");
            process::exec(command.take().unwrap())
        }
    };
    let binary = Path::new(&binary);
    let start = Instant::now();
    let status =
        stage_one::run(&mut command, binary, &args, &test, mode, start).unwrap_or_else(|error| {
            eprintln!("leto test cache: {error}");
            if let Some(command) = command.take() {
                process::exec(command);
            }
            125 << 8
        });
    process::finish(status);
}

fn test_name(args: &[OsString]) -> Option<OsString> {
    if args.iter().any(|arg| arg == "--list") || env::var_os("NEXTEST_BINARY_ID").is_none() {
        return None;
    }
    let name = env::var_os("NEXTEST_TEST_NAME")?;
    // Nextest identifies a per-test harness invocation with the exact filter.
    args.iter().any(|arg| arg == "--exact").then_some(())?;
    args.contains(&name).then_some(name)
}

fn checkout() -> io::Result<PathBuf> {
    if let Some(root) =
        env::var_os("NEXTEST_WORKSPACE_ROOT").or_else(|| env::var_os("LETO_TEST_CACHE_WORKSPACE"))
    {
        return Ok(PathBuf::from(root));
    }
    env::current_dir()
}

struct RunRecord<'a> {
    file: File,
    now: Duration,
    binary: &'a Path,
    test: &'a OsStr,
    checkout: &'a Path,
}

impl RunRecord<'_> {
    #[allow(clippy::too_many_arguments)]
    fn write(
        self,
        key: blake3::Hash,
        digest: blake3::Hash,
        mtime: (i64, i64),
        status: i32,
        setup: Duration,
        duration: Duration,
        evidence: serde_json::Value,
        cache: serde_json::Value,
    ) -> io::Result<()> {
        let env = |key| env::var(key).unwrap_or_default();
        let project = env("LETO_TEST_CACHE_PROJECT");
        let project = if project.is_empty() {
            self.checkout
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        } else {
            project
        };
        let mut record = json!({
            "key": key.to_hex().as_str(), "digest": digest.to_hex().as_str(), "mtime": mtime,
            "binary": self.binary.to_string_lossy(), "test": self.test.to_string_lossy(),
            "worktree": self.checkout.to_string_lossy(), "project": project,
            "binary_id": env("NEXTEST_BINARY_ID"), "profile": env("NEXTEST_PROFILE"),
            "run_id": env("NEXTEST_RUN_ID"),
            "attempt": env("NEXTEST_ATTEMPT").parse::<u32>().ok(),
            "stress": !matches!(env("NEXTEST_STRESS_CURRENT").as_str(), "" | "none"),
            "time_ns": self.now.as_nanos() as u64, "duration_ns": duration.as_nanos() as u64,
            "setup_ns": setup.as_nanos() as u64,
            "outcome": process::outcome(status), "observer": evidence,
            "cache": cache,
        });
        for limit in [None, Some(180), Some(32)] {
            if let Some(limit) = limit {
                for field in [
                    "binary",
                    "test",
                    "worktree",
                    "project",
                    "binary_id",
                    "profile",
                    "run_id",
                ] {
                    if let Some(value) = record[field].as_str() {
                        record[field] = json!(store::clipped(value, limit));
                    }
                }
                record["identity_truncated"] = json!(true);
            }
            match store::append(&self.file, &record) {
                Err(error) if error.kind() == io::ErrorKind::InvalidData && limit != Some(32) => {}
                result => return result,
            }
        }
        unreachable!("final log append returns its result")
    }
}
