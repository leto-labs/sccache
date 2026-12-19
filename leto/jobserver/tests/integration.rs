use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_leto-jobserver"))
}

struct TestDaemon {
    child: Child,
    work: PathBuf,
    link_path: PathBuf,
    socket_path: PathBuf,
    psi_dir: PathBuf,
}

impl TestDaemon {
    fn start(tokens: usize, max_per_owner: usize, psi_enabled: bool) -> Self {
        let rt = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
        let unique = format!(
            "leto-js-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let work = rt.join(unique);
        let mount_dir = work.join("mnt");
        let link_path = work.join("build-jobserver");
        let socket_path = work.join("ctl.sock");
        let psi_dir = work.join("psi");
        fs::create_dir_all(&psi_dir).unwrap();
        fs::write(
            psi_dir.join("io"),
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();
        fs::write(
            psi_dir.join("memory"),
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();

        let mut cmd = Command::new(bin());
        cmd.arg("serve")
            .arg("--tokens")
            .arg(tokens.to_string())
            .arg("--mount-dir")
            .arg(&mount_dir)
            .arg("--path")
            .arg(&link_path)
            .arg("--socket")
            .arg(&socket_path)
            .arg("--max-per-owner")
            .arg(max_per_owner.to_string());
        if psi_enabled {
            cmd.arg("--psi-dir")
                .arg(&psi_dir)
                .arg("--psi-interval-ms")
                .arg("50")
                .arg("--psi-window")
                .arg("3")
                .arg("--psi-high")
                .arg("20.0")
                .arg("--psi-low")
                .arg("8.0")
                .arg("--psi-step")
                .arg("2")
                .arg("--psi-max-withhold-fraction")
                .arg("0.5");
        } else {
            cmd.arg("--psi-disabled");
        }
        let child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn leto-jobserver");

        let d = Self {
            child,
            work,
            link_path,
            socket_path,
            psi_dir,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if d.socket_path.exists() && d.link_path.exists() && d.status().is_ok() {
                return d;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("leto-jobserver did not become ready");
    }

    fn ctl(&self, req: Value) -> Result<Value, String> {
        let mut s = UnixStream::connect(&self.socket_path).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut line = serde_json::to_vec(&req).unwrap();
        line.push(b'\n');
        s.write_all(&line).map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(s);
        let mut reply = String::new();
        reader.read_line(&mut reply).map_err(|e| e.to_string())?;
        serde_json::from_str(&reply).map_err(|e| e.to_string())
    }

    fn status(&self) -> Result<Value, String> {
        self.ctl(json!({ "cmd": "status" }))
    }

    fn wait_status<F: Fn(&Value) -> bool>(&self, desc: &str, pred: F) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = json!(null);
        while Instant::now() < deadline {
            if let Ok(st) = self.status() {
                if pred(&st) {
                    return st;
                }
                last = st;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("timeout waiting for {desc}; last={last}");
    }

    fn set_psi_io(&self, full_avg10: f64) {
        let content = format!(
            "some avg10={full_avg10:.2} avg60=0.00 avg300=0.00 total=0\nfull avg10={full_avg10:.2} avg60=0.00 avg300=0.00 total=0\n"
        );
        let tmp = self.psi_dir.join("io.tmp");
        fs::write(&tmp, content).unwrap();
        fs::rename(&tmp, self.psi_dir.join("io")).unwrap();
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.work);
    }
}

fn open_rw(path: &Path, nonblock: bool) -> fs::File {
    let mut opts = fs::OpenOptions::new();
    opts.read(true).write(true);
    if nonblock {
        opts.custom_flags(libc::O_NONBLOCK);
    }
    opts.open(path).expect("open jobserver token file")
}

#[test]
fn nonblock_poll_resize_and_cap_over_fuse() {
    let d = TestDaemon::start(4, 2, false);
    assert_eq!(d.status().unwrap()["available"], 4);

    // Dual-open like jobserver-rs; cap=2 limits this process to 2 tokens even with 4 available.
    let mut r = open_rw(&d.link_path, true);
    let mut w = open_rw(&d.link_path, false);
    let mut b = [0u8; 1];
    assert_eq!(r.read(&mut b).unwrap(), 1);
    assert_eq!(r.read(&mut b).unwrap(), 1);
    assert_eq!(
        r.read(&mut b).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // poll(POLLIN) must NOT report readable while capped, so capped clients never spin.
    let mut pfd = libc::pollfd {
        fd: r.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
    assert_eq!(rc, 0, "capped owner must not wake POLLIN");

    // Returning 1 token via separate write fh wakes the same TGID.
    assert_eq!(w.write(b"+").unwrap(), 1);
    let rc = unsafe { libc::poll(&mut pfd, 1, 1000) };
    assert_eq!(rc, 1);
    assert_ne!(pfd.revents & libc::POLLIN, 0);
    assert_eq!(r.read(&mut b).unwrap(), 1);

    // Live resize up + raising per-owner cap allows taking 2 more tokens.
    let st = d.ctl(json!({ "cmd": "resize", "capacity": 6 })).unwrap();
    assert_eq!(st["capacity"], 6);
    let st = d
        .ctl(json!({ "cmd": "set_max_per_owner", "max_per_owner": 0 }))
        .unwrap();
    assert_eq!(st["max_per_owner"], 0);
    assert_eq!(r.read(&mut b).unwrap(), 1);
    assert_eq!(r.read(&mut b).unwrap(), 1);
    assert_eq!(d.status().unwrap()["held"], 4);

    drop(r);
    drop(w);
    d.wait_status("reclaim after drop", |s| {
        s["held"] == 0 && s["available"] == 6 && s["reclaimed_total"] == 4
    });
}

#[test]
fn sigkill_reclaims_tokens_immediately() {
    let d = TestDaemon::start(4, 0, false);
    let mut child = Command::new("python3")
        .arg("-c")
        .arg(format!(
            "import os, time\nr=os.open({p:?}, os.O_RDWR)\nw=os.open({p:?}, os.O_RDWR)\nfor _ in range(3): assert os.read(r, 1)==b'+'\nprint('READY', flush=True)\ntime.sleep(60)\n",
            p = d.link_path.to_str().unwrap()
        ))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "READY");
    assert_eq!(d.status().unwrap()["held"], 3);

    child.kill().unwrap();
    child.wait().unwrap();
    let st = d.wait_status("SIGKILL reclaim", |s| {
        s["held"] == 0 && s["available"] == 4 && s["reclaimed_total"] == 3
    });
    assert_eq!(st["owners"], 0);
}

#[test]
fn psi_withholds_and_releases_tokens_live() {
    let d = TestDaemon::start(6, 0, true);
    // Drive io full avg10 above high=20 -> cap = floor(6*0.5) = 3 withheld -> effective = 3.
    d.set_psi_io(40.0);
    let st = d.wait_status("PSI withhold to cap 3", |s| {
        s["withheld"] == 3 && s["effective_capacity"] == 3
    });
    assert_eq!(st["available"], 3);

    // Drop io full avg10 below low=8 -> releases back to withheld=0, effective=6.
    d.set_psi_io(1.0);
    let st = d.wait_status("PSI release to 0", |s| {
        s["withheld"] == 0 && s["effective_capacity"] == 6
    });
    assert_eq!(st["available"], 6);
}

#[test]
fn gnu_make_throttles_and_sigkill_reclaims() {
    let d = TestDaemon::start(2, 0, false);
    let mk = d.work.join("mk");
    fs::create_dir_all(&mk).unwrap();
    fs::write(
        mk.join("Makefile"),
        "all: t1 t2 t3 t4 t5 t6\nt1 t2 t3 t4 t5 t6:\n\t@sleep 0.25\n",
    )
    .unwrap();
    let t0 = Instant::now();
    let status = Command::new("make")
        .arg("-C")
        .arg(&mk)
        .env(
            "MAKEFLAGS",
            format!("-j --jobserver-auth=fifo:{}", d.link_path.display()),
        )
        .env_remove("CARGO_MAKEFLAGS")
        .status()
        .unwrap();
    assert!(status.success());
    // 6 tasks * 0.25s with 1 implicit + 2 FUSE tokens = 3 concurrent => ~0.50s
    assert!(
        t0.elapsed() >= Duration::from_millis(450),
        "make did not throttle: {:?}",
        t0.elapsed()
    );
    d.wait_status("make clean", |s| s["held"] == 0 && s["available"] == 2);
}

#[test]
fn rustc_parallel_codegen_sigkill_reclaims_tokens() {
    let d = TestDaemon::start(4, 0, false);
    let rs = d.work.join("heavy.rs");
    let mut src = String::new();
    for m in 0..16 {
        src.push_str(&format!("pub mod m{m} {{\n"));
        for i in 0..120 {
            src.push_str(&format!(
                "#[inline(never)] pub fn f{i}(mut x: u64) -> u64 {{ for k in 0..300u64 {{ x = x.wrapping_mul(k.wrapping_add({})).rotate_left(((k+x)&63) as u32) ^ (x >> 13); }} x }}\n",
                m * 1000 + i + 1
            ));
        }
        src.push_str("}\n");
    }
    fs::write(&rs, src).unwrap();

    let mut child = Command::new("rustc")
        .args([
            "--crate-type=lib",
            "-O",
            "-C",
            "codegen-units=16",
            rs.to_str().unwrap(),
            "-o",
            d.work.join("libheavy.rlib").to_str().unwrap(),
        ])
        .env(
            "CARGO_MAKEFLAGS",
            format!("-j --jobserver-auth=fifo:{}", d.link_path.display()),
        )
        .env_remove("MAKEFLAGS")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    d.wait_status("rustc holding >= 2 tokens", |s| {
        s["held"].as_u64().unwrap_or(0) >= 2
    });
    child.kill().unwrap();
    child.wait().unwrap();
    let st = d.wait_status("rustc SIGKILL reclaim", |s| {
        s["held"] == 0 && s["available"] == 4 && s["reclaimed_total"].as_u64().unwrap_or(0) >= 2
    });
    assert_eq!(st["owners"], 0);
}

#[test]
fn sigterm_drains_parked_reader_without_aborting() {
    let mut d = TestDaemon::start(1, 0, false);
    let mut holder = open_rw(&d.link_path, false);
    let mut b = [0u8; 1];
    assert_eq!(holder.read(&mut b).unwrap(), 1);

    let token_path = d.link_path.clone();
    let reader = std::thread::spawn(move || {
        let mut r = open_rw(&token_path, false);
        let mut buf = [0u8; 1];
        let n = r
            .read(&mut buf)
            .expect("parked reader must succeed during drain");
        assert_eq!(n, 1);
        assert_eq!(buf[0], b'+');
        assert_eq!(r.write(b"+").unwrap(), 1);
    });
    d.wait_status("reader parked", |s| s["waiters"] == 1);

    // Send SIGTERM: daemon must enter drain mode, remove symlink, and keep serving
    // open handles rather than aborting with ECONNABORTED.
    unsafe {
        libc::kill(d.child.id() as libc::pid_t, libc::SIGTERM);
    }
    d.wait_status("draining", |s| s["draining"] == true);
    assert!(
        !d.link_path.exists(),
        "symlink should be removed when draining"
    );

    // Return token; parked reader wakes and succeeds cleanly.
    assert_eq!(holder.write(b"+").unwrap(), 1);
    reader.join().unwrap();
    drop(holder);

    // Once open_fhs hits 0, daemon exits cleanly with status 0.
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(st) = d.child.try_wait().unwrap() {
            break st;
        }
        assert!(Instant::now() < deadline, "daemon did not exit after drain");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "daemon exit status: {status}");
}

#[test]
fn mixed_poll_and_blocking_readers_share_tokens_fairly() {
    let d = TestDaemon::start(1, 0, false);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut blocking_handles = Vec::new();
    for _ in 0..3 {
        let path = d.link_path.clone();
        let stop = stop.clone();
        blocking_handles.push(std::thread::spawn(move || {
            let mut r = open_rw(&path, false);
            let mut w = open_rw(&path, false);
            let mut count = 0u64;
            let mut buf = [0u8; 1];
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if r.read(&mut buf).is_ok() {
                    count += 1;
                    std::thread::sleep(Duration::from_millis(5));
                    let _ = w.write(b"+");
                }
            }
            count
        }));
    }

    let path = d.link_path.clone();
    let stop_p = stop.clone();
    let poller = std::thread::spawn(move || {
        let mut r = open_rw(&path, true);
        let mut w = open_rw(&path, false);
        let mut count = 0u64;
        let mut buf = [0u8; 1];
        while !stop_p.load(std::sync::atomic::Ordering::Relaxed) {
            match r.read(&mut buf) {
                Ok(1) => {
                    count += 1;
                    std::thread::sleep(Duration::from_millis(5));
                    let _ = w.write(b"+");
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let mut pfd = libc::pollfd {
                        fd: r.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let _ = unsafe { libc::poll(&mut pfd, 1, 100) };
                }
                _ => break,
            }
        }
        count
    });

    std::thread::sleep(Duration::from_millis(1200));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let poll_count = poller.join().unwrap();
    let block_counts: Vec<u64> = blocking_handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect();
    let avg_block = block_counts.iter().sum::<u64>() / block_counts.len() as u64;
    assert!(
        poll_count >= avg_block / 3 && poll_count >= 10,
        "poller starved: poll={poll_count} blocking={block_counts:?}"
    );
}

#[test]
fn second_instance_cannot_hijack_socket() {
    let d = TestDaemon::start(2, 0, false);
    let mount2 = d.work.join("mnt2");
    let out = Command::new(bin())
        .args([
            "serve",
            "--tokens",
            "2",
            "--mount-dir",
            mount2.to_str().unwrap(),
            "--socket",
            d.socket_path.to_str().unwrap(),
            "--psi-disabled",
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "second daemon must fail instance lock"
    );
    assert!(
        d.status().is_ok(),
        "original daemon socket must stay healthy"
    );
}

#[test]
fn unclaimed_poll_reservation_expires_and_wakes_blocking_reader() {
    let d = TestDaemon::start(1, 0, false);
    let mut holder = open_rw(&d.link_path, false);
    let mut b = [0u8; 1];
    assert_eq!(holder.read(&mut b).unwrap(), 1);

    // Register a poller that wakes but intentionally never calls read().
    let poller = open_rw(&d.link_path, true);
    let poller_fd = poller.as_raw_fd();
    let poll_thread = std::thread::spawn(move || {
        let mut pfd = libc::pollfd {
            fd: poller_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 2000) };
        assert_eq!(rc, 1);
        assert_ne!(pfd.revents & libc::POLLIN, 0);
        // Keep fd open briefly without reading so the 50 ms reservation must expire.
        std::thread::sleep(Duration::from_millis(250));
    });
    d.wait_status("poller registered", |s| s["pollers"] == 1);

    // Park a blocking reader behind the poller.
    let token_path = d.link_path.clone();
    let reader = std::thread::spawn(move || {
        let mut r = open_rw(&token_path, false);
        let mut buf = [0u8; 1];
        let t0 = Instant::now();
        assert_eq!(r.read(&mut buf).unwrap(), 1);
        assert_eq!(buf[0], b'+');
        let elapsed = t0.elapsed();
        assert_eq!(r.write(b"+").unwrap(), 1);
        elapsed
    });
    d.wait_status("reader parked behind poller", |s| s["waiters"] == 1);

    // Release the token; poller gets notified and ignores it; within ~50-150 ms
    // the reservation expires and the blocking reader gets the token.
    assert_eq!(holder.write(b"+").unwrap(), 1);
    let elapsed = reader.join().unwrap();
    assert!(
        elapsed >= Duration::from_millis(40) && elapsed < Duration::from_secs(2),
        "unexpected wake latency: {elapsed:?}"
    );
    poll_thread.join().unwrap();
    drop(poller);
    drop(holder);
}

#[test]
fn drain_refuses_widening_over_control_socket_and_allows_shrinking() {
    let mut d = TestDaemon::start(4, 2, false);
    let mut holder = open_rw(&d.link_path, false);
    let mut b = [0u8; 1];
    assert_eq!(holder.read(&mut b).unwrap(), 1);
    assert_eq!(holder.read(&mut b).unwrap(), 1);

    // Park a blocking reader in the same process (capped at 2 while 2 tokens are still free).
    let token_path = d.link_path.clone();
    let reader = std::thread::spawn(move || {
        let mut r = open_rw(&token_path, false);
        let mut buf = [0u8; 1];
        assert_eq!(r.read(&mut buf).unwrap(), 1);
        assert_eq!(buf[0], b'+');
        assert_eq!(r.write(b"+").unwrap(), 1);
    });
    d.wait_status("capped reader parked", |s| s["waiters"] == 1);

    unsafe {
        libc::kill(d.child.id() as libc::pid_t, libc::SIGTERM);
    }
    d.wait_status("draining", |s| s["draining"] == true);

    // Widening capacity, widening max_per_owner, and uncapping (non-zero -> 0) are refused.
    let resp = d.ctl(json!({ "cmd": "resize", "capacity": 6 })).unwrap();
    assert_eq!(resp["ok"], false);
    assert!(
        resp["error"]
            .as_str()
            .is_some_and(|e| e.contains("draining")),
        "unexpected reply: {resp}"
    );

    let resp = d
        .ctl(json!({ "cmd": "set_max_per_owner", "max_per_owner": 3 }))
        .unwrap();
    assert_eq!(resp["ok"], false);
    assert!(
        resp["error"]
            .as_str()
            .is_some_and(|e| e.contains("draining")),
        "unexpected reply: {resp}"
    );

    let resp = d
        .ctl(json!({ "cmd": "set_max_per_owner", "max_per_owner": 0 }))
        .unwrap();
    assert_eq!(resp["ok"], false);
    assert!(
        resp["error"]
            .as_str()
            .is_some_and(|e| e.contains("draining")),
        "unexpected reply: {resp}"
    );

    let st = d.status().unwrap();
    assert_eq!(st["capacity"], 4);
    assert_eq!(st["max_per_owner"], 2);
    assert_eq!(st["waiters"], 1);

    // Equal no-ops and shrinks succeed, and widening back is refused.
    let st = d.ctl(json!({ "cmd": "resize", "capacity": 4 })).unwrap();
    assert_eq!(st["ok"], true);
    assert_eq!(st["capacity"], 4);

    let st = d.ctl(json!({ "cmd": "resize", "capacity": 3 })).unwrap();
    assert_eq!(st["ok"], true);
    assert_eq!(st["capacity"], 3);

    let st = d
        .ctl(json!({ "cmd": "set_max_per_owner", "max_per_owner": 2 }))
        .unwrap();
    assert_eq!(st["ok"], true);
    assert_eq!(st["max_per_owner"], 2);

    let st = d
        .ctl(json!({ "cmd": "set_max_per_owner", "max_per_owner": 1 }))
        .unwrap();
    assert_eq!(st["ok"], true);
    assert_eq!(st["max_per_owner"], 1);

    let resp = d
        .ctl(json!({ "cmd": "set_max_per_owner", "max_per_owner": 2 }))
        .unwrap();
    assert_eq!(resp["ok"], false);

    // Return both tokens so the parked reader drops below the new cap=1, completes, and drains.
    assert_eq!(holder.write(b"++").unwrap(), 2);
    reader.join().unwrap();
    drop(holder);

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(st) = d.child.try_wait().unwrap() {
            break st;
        }
        assert!(Instant::now() < deadline, "daemon did not exit after drain");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "daemon exit status: {status}");

    // Unlimited (0) -> bounded (N > 0) shrink is allowed during drain; N -> 0 is then refused.
    let mut d2 = TestDaemon::start(4, 0, false);
    let holder2 = open_rw(&d2.link_path, false);
    unsafe {
        libc::kill(d2.child.id() as libc::pid_t, libc::SIGTERM);
    }
    d2.wait_status("d2 draining", |s| s["draining"] == true);

    let st = d2
        .ctl(json!({ "cmd": "set_max_per_owner", "max_per_owner": 0 }))
        .unwrap();
    assert_eq!(st["ok"], true);
    assert_eq!(st["max_per_owner"], 0);

    let st = d2
        .ctl(json!({ "cmd": "set_max_per_owner", "max_per_owner": 2 }))
        .unwrap();
    assert_eq!(st["ok"], true);
    assert_eq!(st["max_per_owner"], 2);

    let resp = d2
        .ctl(json!({ "cmd": "set_max_per_owner", "max_per_owner": 0 }))
        .unwrap();
    assert_eq!(resp["ok"], false);
    assert_eq!(d2.status().unwrap()["max_per_owner"], 2);

    drop(holder2);
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(st) = d2.child.try_wait().unwrap() {
            break st;
        }
        assert!(Instant::now() < deadline, "d2 did not exit after drain");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "d2 exit status: {status}");
}
