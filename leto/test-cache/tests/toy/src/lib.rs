#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::process::{self, Command};
    use std::time::Duration;

    #[test]
    fn pure() {
        assert_eq!(2 + 2, 4);
        println!("stdout marker");
        eprintln!("stderr marker");
    }

    #[test]
    #[ignore]
    fn private_temp() {
        assert!(std::env::var_os("TOY_UNKEYED").is_none());
        let tmp = std::env::temp_dir();
        assert!(std::fs::read_dir(&tmp).unwrap().next().is_none());
        let path = tmp.join("scratch");
        std::fs::write(&path, b"test").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"test");
    }

    #[test]
    #[ignore]
    fn swallowed_denial() {
        let _ = std::fs::read("fixture.txt");
        let _ = TcpListener::bind((Ipv4Addr::LOCALHOST, 0));
    }

    #[test]
    #[ignore]
    fn metadata_only() {
        assert!(std::fs::metadata("fixture.txt").unwrap().is_file());
    }

    #[test]
    #[ignore]
    fn verification() {
        println!("{}", std::env::var("TOY_UNKEYED").unwrap_or_default());
    }

    #[test]
    #[ignore]
    fn verification_signal() {
        if std::env::var_os("TOY_UNKEYED").is_some() {
            killed();
        }
    }

    #[test]
    #[ignore]
    fn prints_keyed_values() {
        println!("{}", std::env::var("AWS_SECRET_ACCESS_KEY").unwrap());
        eprintln!("{}", std::env::var("ALCHEMY_API_KEY").unwrap());
    }

    #[test]
    fn ancestor_lookups() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(std::fs::canonicalize(".").unwrap(), cwd);
        let parent = cwd.parent().unwrap();
        assert_eq!(std::fs::canonicalize(parent).unwrap(), parent);
        assert!(std::fs::metadata("/").unwrap().is_dir());
        assert!(
            std::fs::metadata(std::env::temp_dir().parent().unwrap())
                .unwrap()
                .is_dir()
        );
        drop(std::fs::read_dir("..").unwrap());
    }

    #[test]
    fn ancestor_listing() {
        assert!(std::fs::read_dir("..").unwrap().next().unwrap().is_ok());
    }

    #[test]
    fn outside_read() {
        let temp = std::env::temp_dir();
        let outside = temp.parent().unwrap().join("outside.txt");
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "outside\n");
    }

    #[test]
    fn files() {
        assert!(!std::path::Path::new("absent.txt").exists());
        assert_eq!(std::fs::read_to_string("fixture.txt").unwrap(), "fixture\n");
        assert!(
            std::fs::read_dir(".")
                .unwrap()
                .any(|entry| entry.unwrap().file_name() == "fixture.txt")
        );
    }

    #[test]
    fn network() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _peer = listener.accept().unwrap();
    }

    #[test]
    fn exec() {
        let child = Command::new("/bin/cat")
            .arg("fixture.txt")
            .output()
            .unwrap();
        assert!(child.status.success());
        assert_eq!(child.stdout, b"fixture\n");
    }

    #[test]
    fn other() {
        std::fs::write("outside-tmp.txt", b"write").unwrap();
        std::fs::remove_file("outside-tmp.txt").unwrap();
    }

    #[test]
    fn killed() {
        unsafe extern "C" {
            fn raise(sig: i32) -> i32;
        }
        // SAFETY: SIGTERM (15) is a valid signal number on Linux.
        unsafe { raise(15) };
    }

    #[test]
    fn timeout() {
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        println!("timeout ready");
        std::io::stdout().flush().unwrap();
        let _ = child.wait();
    }

    #[test]
    #[ignore]
    fn stdin() {
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input).unwrap();
        assert_eq!(input, "stdin marker");
        print!("{input}");
    }

    #[test]
    #[ignore]
    fn relay() {
        println!("relay ready");
        std::thread::sleep(Duration::from_secs(30));
    }

    #[test]
    #[ignore]
    fn explicit_exit() {
        println!("exit stdout");
        eprintln!("exit stderr");
        process::exit(37);
    }

    #[test]
    #[ignore]
    fn sysfs_topology() {
        let _ = std::fs::read_dir("/sys/devices/system/cpu").unwrap().count();
        let online = std::fs::read_to_string("/sys/devices/system/cpu/online").unwrap();
        assert!(!online.trim().is_empty());
        let _ = std::fs::read_to_string("/sys/devices/system/cpu/cpu0/topology/core_id");
        let _ = std::fs::read_to_string("/sys/devices/system/node/online");
        let _ = std::fs::read_to_string("/sys/devices/system/node/node0/cpulist");
        let _ = std::fs::read_to_string("/sys/devices/system/node/node0/meminfo");
        if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
            for entry in entries.flatten() {
                let _ = std::fs::read_to_string(entry.path().join("device/numa_node"));
            }
        }
        println!("topology ok");
    }

    #[test]
    #[ignore]
    fn sysfs_volatile() {
        // Non-allowlisted sysfs attribute must remain impure.
        let _ = std::fs::read_to_string("/sys/devices/system/node/node0/vmstat");
        println!("volatile read attempted");
    }

    #[test]
    #[ignore]
    fn dev_null_write() {
        let mut f = std::fs::File::create("/dev/null").unwrap();
        f.write_all(b"discarded").unwrap();
        // Linux returns EINVAL for ftruncate on character devices; exercise the syscall too.
        let _ = f.set_len(0);
        println!("dev_null ok");
    }

    #[test]
    #[ignore]
    fn owned_memfd() {
        unsafe extern "C" {
            fn memfd_create(name: *const i8, flags: u32) -> i32;
            fn ftruncate(fd: i32, length: i64) -> i32;
            fn close(fd: i32) -> i32;
        }
        let fd = unsafe { memfd_create(c"toy-memfd".as_ptr(), 1) };
        assert!(fd > 2);
        assert_eq!(unsafe { ftruncate(fd, 64) }, 0);
        unsafe { close(fd) };
        println!("memfd ok");
    }

    #[test]
    #[ignore]
    fn ancestor_dir_open_walk() {
        unsafe extern "C" {
            fn openat(dirfd: i32, pathname: *const i8, flags: i32) -> i32;
            fn close(fd: i32) -> i32;
        }
        // Matches no-follow walkers that open "/" with plain O_RDONLY, then O_DIRECTORY, or O_PATH.
        let root_file = std::fs::File::open("/").unwrap();
        drop(root_file);
        const AT_FDCWD: i32 = -100;
        const O_RDONLY: i32 = 0;
        const O_DIRECTORY: i32 = 0o200000;
        const O_NOFOLLOW: i32 = 0o400000;
        const O_CLOEXEC: i32 = 0o2000000;
        const O_PATH: i32 = 0o10000000;
        let temp = std::env::temp_dir();
        let first_dir = temp
            .components()
            .find_map(|c| match c {
                std::path::Component::Normal(name) => Some(std::ffi::CString::new(name.as_encoded_bytes()).unwrap()),
                _ => None,
            })
            .unwrap();
        for flags in [
            O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
            O_PATH | O_DIRECTORY | O_CLOEXEC,
        ] {
            let fd = unsafe { openat(AT_FDCWD, c"/".as_ptr(), flags) };
            assert!(fd >= 0);
            let child = unsafe { openat(fd, first_dir.as_ptr(), O_RDONLY | O_DIRECTORY | O_CLOEXEC) };
            assert!(child >= 0);
            unsafe {
                close(child);
                close(fd);
            }
        }
        println!("ancestor walk ok");
    }

    #[test]
    #[ignore]
    fn seeded_home() {
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        let alias = std::path::PathBuf::from(std::env::var_os("MARKETS_FIXTURE_HOME").unwrap());
        assert_eq!(home, alias);
        let cfg = std::fs::read_to_string(home.join("data/cfg.json")).unwrap();
        let scratch = home.join("data/output.txt");
        std::fs::write(&scratch, format!("wrote:{cfg}")).unwrap();
        assert_eq!(std::fs::read_to_string(&scratch).unwrap(), format!("wrote:{cfg}"));
        println!("seeded:{cfg}");
    }
}
