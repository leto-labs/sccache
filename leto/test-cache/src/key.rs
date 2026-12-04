use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::{
    observer,
    store::{self, Stamp},
};

pub const LOADER: &str = "/lib64/ld-linux-x86-64.so.2";
const LOADER_CONFIG: &[&str] = &["/etc/ld.so.cache", "/etc/ld.so.preload"];
const DEFAULT_ENV: &str = "LANG,LC_*,TZ,RUST_*,PROPTEST_*";
const PATH_ENV: [&str; 2] = ["CARGO_MANIFEST_DIR", "NEXTEST_WORKSPACE_ROOT"];
const SEED_MAX_ENTRIES: usize = 128;
const SEED_MAX_BYTES: usize = 4 * 1024 * 1024;
const SEED_MAX_DEPTH: usize = 16;

pub struct Identity {
    pub key: blake3::Hash,
    pub binary_digest: blake3::Hash,
    pub mtime: (i64, i64),
    pub libraries: Vec<PathBuf>,
}

pub struct HostTopology {
    pub digest: blake3::Hash,
    pub sysfs_files: Vec<PathBuf>,
    pub sysfs_dirs: Vec<PathBuf>,
    pub sysfs_lookups: BTreeSet<PathBuf>,
    pub absent_sysfs: BTreeSet<PathBuf>,
}

pub struct SeedFile {
    rel_path: PathBuf,
    mode: u32,
    bytes: Vec<u8>,
}

pub struct SeedDir {
    rel_path: PathBuf,
    mode: u32,
}

pub struct SeedHome {
    pub digest: blake3::Hash,
    pub aliases: Vec<OsString>,
    root_mode: u32,
    dirs: Vec<SeedDir>,
    files: Vec<SeedFile>,
}

impl SeedHome {
    pub fn materialize(&self, target: &Path) -> io::Result<()> {
        fs::DirBuilder::new().mode(0o700).create(target)?;
        for dir in &self.dirs {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(target.join(&dir.rel_path))?;
        }
        for file in &self.files {
            let dest = target.join(&file.rel_path);
            fs::write(&dest, &file.bytes)?;
            fs::set_permissions(&dest, fs::Permissions::from_mode(file.mode))?;
        }
        // Apply directory modes deepest-first so restrictive modes do not block population.
        let mut dirs: Vec<&SeedDir> = self.dirs.iter().collect();
        dirs.sort_by(|a, b| {
            b.rel_path
                .components()
                .count()
                .cmp(&a.rel_path.components().count())
                .then_with(|| b.rel_path.cmp(&a.rel_path))
        });
        for dir in dirs {
            fs::set_permissions(
                target.join(&dir.rel_path),
                fs::Permissions::from_mode(dir.mode),
            )?;
        }
        fs::set_permissions(target, fs::Permissions::from_mode(self.root_mode))?;
        Ok(())
    }
}

pub struct StageOne {
    pub environment: BTreeMap<OsString, OsString>,
    pub output_key: [u8; 32],
    pub stamps: Vec<(PathBuf, Stamp)>,
    pub topology: HostTopology,
    pub seed_home: Option<SeedHome>,
}

impl StageOne {
    pub fn unchanged(&self) -> bool {
        self.stamps
            .iter()
            .all(|(path, saved)| Stamp::read(path).is_ok_and(|stamp| stamp == *saved))
            && collect_topology().is_ok_and(|current| current.digest == self.topology.digest)
    }
}

fn field(hash: &mut blake3::Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn normalized(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            _ => result.push(part),
        }
    }
    result
}

fn based_path(value: &OsStr, bases: &[PathBuf]) -> OsString {
    let path = Path::new(value);
    if !path.is_absolute() {
        return value.to_owned();
    }
    let path = normalized(path);
    let Some(relative) = bases
        .iter()
        .filter_map(|base| {
            path.strip_prefix(base)
                .ok()
                .map(|relative| (base.as_os_str().len(), relative))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, relative)| relative)
    else {
        return value.to_owned();
    };
    Path::new(".").join(relative).into_os_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FilteredEnv {
    vars: BTreeMap<OsString, OsString>,
    manifest_len: usize,
    workspace_len: usize,
}

fn filtered_env(
    env: impl IntoIterator<Item = (OsString, OsString)>,
    configured: &str,
    bases: &[PathBuf],
    excluded: &[OsString],
) -> FilteredEnv {
    let rules: Vec<_> = DEFAULT_ENV
        .split(',')
        .chain(configured.split(','))
        .filter(|rule| !rule.is_empty())
        .collect();
    let mut vars = BTreeMap::new();
    let mut manifest_len = 0;
    let mut workspace_len = 0;
    for (name, mut value) in env {
        if excluded.contains(&name) {
            continue;
        }
        let bytes = name.as_bytes();
        if PATH_ENV.iter().any(|key| name == *key) {
            if name == PATH_ENV[0] {
                manifest_len = value.len();
            } else if name == PATH_ENV[1] {
                workspace_len = value.len();
            }
            value = based_path(&value, bases);
        } else if bytes == b"TMPDIR"
            || bytes.starts_with(b"NEXTEST_")
            || bytes == b"NEXTEST"
            || bytes.starts_with(b"LETO_TEST_CACHE")
            || !(bytes.starts_with(b"CARGO_PKG_")
                || rules.iter().any(|rule| {
                    rule.strip_suffix('*')
                        .map_or(bytes == rule.as_bytes(), |prefix| {
                            bytes.starts_with(prefix.as_bytes())
                        })
                }))
        {
            continue;
        }
        vars.insert(name, value);
    }
    FilteredEnv {
        vars,
        manifest_len,
        workspace_len,
    }
}

pub fn stage_one(
    root: &Path,
    input: &Path,
    args: &[OsString],
    checkout: &Path,
    now: Duration,
    write_memo: bool,
) -> io::Result<(Identity, StageOne)> {
    let cwd = std::env::current_dir()?;
    let binary = fs::canonicalize(cwd.join(input))?;
    let stamp = Stamp::read(&binary)?;
    let binary_digest = store::digest(root, &binary, stamp, now, write_memo)?;
    if std::env::var_os("LD_PRELOAD").is_some_and(|v| !v.is_empty()) {
        return Err(io::Error::other(
            "cannot run stage-one cache with LD_PRELOAD",
        ));
    }
    let loader_env = loader_environment(std::env::vars_os());
    let libraries = closure(root, &binary, binary_digest, &cwd, &loader_env, write_memo)?;
    let configured = std::env::var("LETO_TEST_CACHE_ENV").unwrap_or_default();
    let mut bases = vec![normalized(checkout)];
    if let Some(value) = std::env::var_os("SCCACHE_BASEDIRS") {
        bases.extend(
            value
                .as_bytes()
                .split(|&b| b == b':')
                .map(OsStr::from_bytes)
                .map(Path::new)
                .filter(|p| p.is_absolute())
                .map(normalized),
        );
    }
    let mut stamps = Vec::new();
    let seed_home = load_seed_home(root, checkout, &mut stamps)?;
    let mut excluded = Vec::new();
    if let Some(seed) = &seed_home {
        excluded.push(OsString::from("HOME"));
        excluded.extend(seed.aliases.iter().cloned());
    }
    let environment = filtered_env(std::env::vars_os(), &configured, &bases, &excluded);
    let topology = collect_topology()?;

    let mut profile = blake3::Hasher::new();
    field(&mut profile, observer::PROFILE.as_bytes());
    for instruction in observer::filter() {
        profile.update(&instruction.code.to_le_bytes());
        profile.update(&[instruction.jt, instruction.jf]);
        profile.update(&instruction.k.to_le_bytes());
    }
    field(&mut profile, DEFAULT_ENV.as_bytes());
    field(&mut profile, configured.as_bytes());
    let mut linked = Vec::with_capacity(libraries.len());
    for path in &libraries {
        let lib_stamp = Stamp::read(path)?;
        linked.push((path, store::digest(root, path, lib_stamp, now, write_memo)?));
        stamps.push((path.clone(), lib_stamp));
    }

    // SAFETY: uname initializes the utsname on success and its fields are NUL-terminated.
    let mut host: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut host) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let kernel = unsafe { CStr::from_ptr(host.release.as_ptr()) }.to_bytes();
    let base_key = compose(
        profile.finalize(),
        binary_digest,
        &linked,
        args,
        &environment,
        kernel,
        topology.digest,
        seed_home.as_ref().map(|seed| seed.digest),
    );
    if Stamp::read(&binary)? != stamp {
        return Err(io::Error::other("test binary changed while computing key"));
    }

    let execution = filtered_env(std::env::vars_os(), &configured, &[], &excluded).vars;
    let effective_loader_env = loader_environment(execution.clone());
    if effective_loader_env != loader_env
        && closure(
            root,
            &binary,
            binary_digest,
            &cwd,
            &effective_loader_env,
            write_memo,
        )? != libraries
    {
        return Err(io::Error::other(
            "filtered environment changes the library closure",
        ));
    }
    if execution
        .keys()
        .any(|name| name.as_bytes().starts_with(b"LD_") && !effective_loader_env.contains_key(name))
    {
        return Err(io::Error::other("unsupported keyed dynamic-loader setting"));
    }
    stamps.push((cwd.join(input), stamp));

    let key = crate::sandbox::key(base_key);
    let mut output_key = blake3::Hasher::new_derive_key("leto test cache captured output v2");
    for (name, value) in &environment.vars {
        field(&mut output_key, name.as_bytes());
        field(&mut output_key, value.as_bytes());
    }
    if let Some(seed) = &seed_home {
        field(&mut output_key, seed.digest.as_bytes());
    }
    field(&mut output_key, key.as_bytes());

    Ok((
        Identity {
            key,
            binary_digest,
            mtime: stamp.mtime,
            libraries,
        },
        StageOne {
            environment: execution,
            output_key: *output_key.finalize().as_bytes(),
            stamps,
            topology,
            seed_home,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn compose(
    profile: blake3::Hash,
    binary: blake3::Hash,
    libraries: &[(&PathBuf, blake3::Hash)],
    args: &[OsString],
    env: &FilteredEnv,
    kernel: &[u8],
    topology: blake3::Hash,
    seed_home: Option<blake3::Hash>,
) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    field(&mut hash, b"leto-test-key-v2");
    field(&mut hash, profile.as_bytes());
    field(&mut hash, binary.as_bytes());
    field(&mut hash, &(libraries.len() as u64).to_le_bytes());
    for (path, digest) in libraries {
        field(&mut hash, path.as_os_str().as_bytes());
        field(&mut hash, digest.as_bytes());
    }
    field(&mut hash, &(args.len() as u64).to_le_bytes());
    for arg in args {
        field(&mut hash, arg.as_bytes());
    }
    field(&mut hash, &(env.vars.len() as u64).to_le_bytes());
    for (name, value) in &env.vars {
        field(&mut hash, name.as_bytes());
        field(&mut hash, value.as_bytes());
    }
    field(&mut hash, &(env.manifest_len as u64).to_le_bytes());
    field(&mut hash, &(env.workspace_len as u64).to_le_bytes());
    field(&mut hash, kernel);
    field(&mut hash, std::env::consts::ARCH.as_bytes());
    field(&mut hash, topology.as_bytes());
    match seed_home {
        Some(digest) => {
            field(&mut hash, b"seed-home-v1");
            field(&mut hash, digest.as_bytes());
        }
        None => field(&mut hash, b"no-seed-home"),
    }
    hash.finalize()
}

fn cpu_affinity_mask() -> io::Result<Vec<u8>> {
    // Query with an expanding buffer so hosts with >1024 CPUs work fail-closed.
    for bytes in [128usize, 512, 2048, 8192] {
        let mut mask = vec![0u8; bytes];
        // SAFETY: raw syscall writes at most `bytes` into `mask`.
        let rc = unsafe { libc::syscall(libc::SYS_sched_getaffinity, 0, bytes, mask.as_mut_ptr()) };
        if rc >= 0 {
            mask.truncate(rc as usize);
            return Ok(mask);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINVAL) {
            return Err(err);
        }
    }
    Err(io::Error::other(
        "sched_getaffinity mask exceeds 65536 CPUs",
    ))
}

fn proc_status_field(status: &str, key: &str) -> io::Result<String> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(key).map(|rest| rest.trim().to_owned()))
        .ok_or_else(|| io::Error::other(format!("missing {key} in /proc/self/status")))
}

fn read_optional_sysfs(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn collect_topology() -> io::Result<HostTopology> {
    let mut hash = blake3::Hasher::new_derive_key("leto test cache host topology v1");
    let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    field(&mut hash, boot_id.trim().as_bytes());
    field(&mut hash, &cpu_affinity_mask()?);
    let status = fs::read_to_string("/proc/self/status")?;
    field(
        &mut hash,
        proc_status_field(&status, "Cpus_allowed_list:")?.as_bytes(),
    );
    field(
        &mut hash,
        proc_status_field(&status, "Mems_allowed_list:")?.as_bytes(),
    );

    for path in [
        "/sys/devices/system/cpu/online",
        "/sys/devices/system/cpu/possible",
        "/sys/devices/system/cpu/present",
        "/sys/devices/system/cpu/isolated",
        "/sys/devices/system/cpu/kernel_max",
        "/sys/devices/system/cpu/smt/active",
        "/sys/devices/system/cpu/smt/control",
        "/sys/devices/system/node/online",
        "/sys/devices/system/node/possible",
        "/sys/devices/system/node/has_cpu",
        "/sys/devices/system/node/has_memory",
        "/sys/devices/system/node/has_normal_memory",
        "/sys/kernel/mm/transparent_hugepage/enabled",
        "/sys/kernel/mm/transparent_hugepage/defrag",
    ] {
        field(&mut hash, path.as_bytes());
        match read_optional_sysfs(Path::new(path))? {
            Some(bytes) => {
                field(&mut hash, b"present");
                field(&mut hash, &bytes);
            }
            None => field(&mut hash, b"absent"),
        }
    }

    let node_root = Path::new("/sys/devices/system/node");
    if let Ok(entries) = fs::read_dir(node_root) {
        let mut nodes: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    n.strip_prefix("node")
                        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                })
            })
            .collect();
        nodes.sort();
        field(&mut hash, &(nodes.len() as u64).to_le_bytes());
        for node_dir in nodes {
            field(&mut hash, node_dir.as_os_str().as_bytes());
            for attr in ["cpulist", "cpumap", "distance"] {
                let path = node_dir.join(attr);
                field(&mut hash, attr.as_bytes());
                match read_optional_sysfs(&path)? {
                    Some(bytes) => {
                        field(&mut hash, b"present");
                        field(&mut hash, &bytes);
                    }
                    None => field(&mut hash, b"absent"),
                }
            }
            // Key static MemTotal from node meminfo rather than volatile MemFree.
            if let Some(meminfo) = read_optional_sysfs(&node_dir.join("meminfo"))? {
                let text = String::from_utf8_lossy(&meminfo);
                let total = text
                    .lines()
                    .find(|line| line.contains("MemTotal:"))
                    .unwrap_or("");
                field(&mut hash, b"memtotal");
                field(&mut hash, total.trim().as_bytes());
            } else {
                field(&mut hash, b"memtotal-absent");
            }
        }
    }

    let mut sysfs_files = Vec::new();
    let mut sysfs_dirs = Vec::new();
    let mut sysfs_lookups = BTreeSet::new();
    let mut absent_sysfs = BTreeSet::new();
    let mut irqs = BTreeSet::new();
    let record_absent = |absent: &mut BTreeSet<PathBuf>,
                         entry_path: &Path,
                         resolved_entry: Option<&Path>,
                         rel: &str| {
        absent.insert(entry_path.join(rel));
        if let Some(res) = resolved_entry {
            absent.insert(res.join(rel));
        }
    };
    for class in ["net", "nvme"] {
        let dir = Path::new("/sys/class").join(class);
        field(&mut hash, class.as_bytes());
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                field(&mut hash, b"class-absent");
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut names: Vec<OsString> = entries
            .map(|entry| Ok(entry?.file_name()))
            .collect::<io::Result<_>>()?;
        names.sort();
        field(&mut hash, &(names.len() as u64).to_le_bytes());
        for name in names {
            field(&mut hash, name.as_bytes());
            let entry_path = dir.join(&name);
            let resolved_entry = fs::canonicalize(&entry_path).ok();
            // Record device/numa_node
            let numa_path = entry_path.join("device/numa_node");
            match read_optional_sysfs(&numa_path) {
                Ok(Some(bytes)) => {
                    let canonical = fs::canonicalize(&numa_path)?;
                    field(&mut hash, b"numa-present");
                    field(&mut hash, canonical.as_os_str().as_bytes());
                    field(&mut hash, &bytes);
                    sysfs_files.push(canonical);
                }
                Ok(None) => {
                    field(&mut hash, b"numa-absent");
                    record_absent(
                        &mut absent_sysfs,
                        &entry_path,
                        resolved_entry.as_deref(),
                        "device/numa_node",
                    );
                    record_absent(
                        &mut absent_sysfs,
                        &entry_path,
                        resolved_entry.as_deref(),
                        "device",
                    );
                }
                Err(error) => return Err(error),
            }
            // Record device/driver symlink
            let driver_path = entry_path.join("device/driver");
            match fs::read_link(&driver_path) {
                Ok(target) => {
                    field(&mut hash, b"driver-present");
                    field(&mut hash, target.as_os_str().as_bytes());
                    sysfs_lookups.insert(driver_path.clone());
                    if let Ok(canon) = fs::canonicalize(&driver_path) {
                        sysfs_lookups.insert(canon);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    field(&mut hash, b"driver-absent");
                    record_absent(
                        &mut absent_sysfs,
                        &entry_path,
                        resolved_entry.as_deref(),
                        "device/driver",
                    );
                }
                Err(error) => return Err(error),
            }
            // Record device/msi_irqs directory
            let msi_path = entry_path.join("device/msi_irqs");
            match fs::read_dir(&msi_path) {
                Ok(entries) => {
                    let mut msi_names: Vec<OsString> = entries
                        .map(|e| Ok(e?.file_name()))
                        .collect::<io::Result<_>>()?;
                    msi_names.sort();
                    let canonical = fs::canonicalize(&msi_path)?;
                    field(&mut hash, b"msi-present");
                    field(&mut hash, &(msi_names.len() as u64).to_le_bytes());
                    for irq_name in &msi_names {
                        field(&mut hash, irq_name.as_bytes());
                        if let Some(n) = irq_name.to_str().and_then(|s| s.parse::<usize>().ok()) {
                            irqs.insert(n);
                        }
                    }
                    sysfs_dirs.push(canonical);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    field(&mut hash, b"msi-absent");
                    record_absent(
                        &mut absent_sysfs,
                        &entry_path,
                        resolved_entry.as_deref(),
                        "device/msi_irqs",
                    );
                }
                Err(error) => return Err(error),
            }
            // Record device/irq attribute
            let irq_path = entry_path.join("device/irq");
            match read_optional_sysfs(&irq_path) {
                Ok(Some(bytes)) => {
                    let canonical = fs::canonicalize(&irq_path)?;
                    field(&mut hash, b"irq-present");
                    field(&mut hash, &bytes);
                    if let Ok(s) = std::str::from_utf8(&bytes)
                        && let Ok(n) = s.trim().parse::<usize>()
                        && n > 0
                    {
                        irqs.insert(n);
                    }
                    sysfs_files.push(canonical);
                }
                Ok(None) => {
                    field(&mut hash, b"irq-absent");
                    record_absent(
                        &mut absent_sysfs,
                        &entry_path,
                        resolved_entry.as_deref(),
                        "device/irq",
                    );
                }
                Err(error) => return Err(error),
            }
        }
    }
    field(&mut hash, &(irqs.len() as u64).to_le_bytes());
    for irq in irqs {
        let actions = PathBuf::from(format!("/sys/kernel/irq/{irq}/actions"));
        field(&mut hash, &(irq as u64).to_le_bytes());
        match read_optional_sysfs(&actions) {
            Ok(Some(bytes)) => {
                field(&mut hash, b"actions-present");
                field(&mut hash, &bytes);
                sysfs_files.push(actions);
            }
            Ok(None) => {
                field(&mut hash, b"actions-absent");
                absent_sysfs.insert(actions);
            }
            Err(error) => return Err(error),
        }
    }
    sysfs_files.sort();
    sysfs_files.dedup();
    sysfs_dirs.sort();
    sysfs_dirs.dedup();
    Ok(HostTopology {
        digest: hash.finalize(),
        sysfs_files,
        sysfs_dirs,
        sysfs_lookups,
        absent_sysfs,
    })
}

fn parse_home_aliases(raw: Option<&OsStr>) -> io::Result<Vec<OsString>> {
    let Some(raw) = raw.filter(|v| !v.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut aliases = BTreeSet::new();
    for part in raw.as_bytes().split(|&b| b == b',') {
        if part.is_empty()
            || part.contains(&b'=')
            || part.contains(&0)
            || part == b"HOME"
            || part == b"TMPDIR"
            || part == b"TEMP"
            || part == b"TMP"
            || part == b"PATH"
            || part.starts_with(b"LD_")
            || part.starts_with(b"CARGO_")
            || part.starts_with(b"NEXTEST")
            || part.starts_with(b"LETO_TEST_CACHE")
        {
            return Err(io::Error::other(
                "invalid or reserved name in LETO_TEST_CACHE_HOME_ALIASES",
            ));
        }
        aliases.insert(OsString::from_vec(part.to_vec()));
    }
    Ok(aliases.into_iter().collect())
}

fn openat_nofollow(dir_fd: libc::c_int, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: name is a valid NUL-terminated string and dir_fd is an open directory descriptor.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a newly owned file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn fstat_fd(fd: libc::c_int) -> io::Result<libc::stat> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat initializes stat on success.
    if unsafe { libc::fstat(fd, &mut stat) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}

fn fstatat_nofollow(dir_fd: libc::c_int, name: &CStr) -> io::Result<libc::stat> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstatat initializes stat on success without following symlinks.
    if unsafe { libc::fstatat(dir_fd, name.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}

fn stamp_from_stat(stat: &libc::stat) -> Stamp {
    Stamp::from_raw(
        stat.st_dev,
        stat.st_ino,
        stat.st_size as u64,
        (stat.st_mtime, stat.st_mtime_nsec),
        (stat.st_ctime, stat.st_ctime_nsec),
    )
}

struct SeedWalk {
    dirs: Vec<SeedDir>,
    files: Vec<SeedFile>,
    stamps: Vec<(PathBuf, Stamp)>,
    entries: usize,
    bytes: usize,
}

fn walk_seed_dir(
    dir_fd: libc::c_int,
    abs_dir: &Path,
    rel_dir: &Path,
    depth: usize,
    walk: &mut SeedWalk,
) -> io::Result<()> {
    if depth > SEED_MAX_DEPTH {
        return Err(io::Error::other(
            "LETO_TEST_CACHE_SEED_HOME exceeds max depth",
        ));
    }
    // SAFETY: dup + fdopendir takes ownership of the duplicated descriptor only.
    let dup_fd = unsafe { libc::fcntl(dir_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let dirp = unsafe { libc::fdopendir(dup_fd) };
    if dirp.is_null() {
        let err = io::Error::last_os_error();
        unsafe { libc::close(dup_fd) };
        return Err(err);
    }
    let mut names: Vec<Vec<u8>> = Vec::new();
    let read_result = (|| -> io::Result<()> {
        loop {
            unsafe { *libc::__errno_location() = 0 };
            let entry = unsafe { libc::readdir(dirp) };
            if entry.is_null() {
                let err = unsafe { *libc::__errno_location() };
                if err != 0 {
                    return Err(io::Error::from_raw_os_error(err));
                }
                break;
            }
            // SAFETY: d_name is NUL-terminated in a valid dirent returned by readdir.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name == b"." || name == b".." {
                continue;
            }
            walk.entries += 1;
            if walk.entries > SEED_MAX_ENTRIES {
                return Err(io::Error::other(
                    "LETO_TEST_CACHE_SEED_HOME exceeds entry limit",
                ));
            }
            names.push(name.to_vec());
        }
        Ok(())
    })();
    // SAFETY: dirp is a valid DIR* opened by fdopendir.
    unsafe { libc::closedir(dirp) };
    read_result?;

    names.sort();
    for raw_name in names {
        let cname = CString::new(raw_name.clone())
            .map_err(|_| io::Error::other("invalid seed home filename"))?;
        let name_os = OsStr::from_bytes(&raw_name);
        let rel_path = if rel_dir.as_os_str().is_empty() {
            PathBuf::from(name_os)
        } else {
            rel_dir.join(name_os)
        };
        let abs_path = abs_dir.join(name_os);
        let pre = fstatat_nofollow(dir_fd, &cname)?;
        let pre_type = pre.st_mode & libc::S_IFMT;
        if !matches!(pre_type, libc::S_IFDIR | libc::S_IFREG) {
            return Err(io::Error::other(
                "LETO_TEST_CACHE_SEED_HOME contains unsupported non-regular entry",
            ));
        }
        let open_flags = if pre_type == libc::S_IFDIR {
            libc::O_RDONLY | libc::O_DIRECTORY
        } else {
            libc::O_RDONLY | libc::O_NONBLOCK
        };
        let fd = openat_nofollow(dir_fd, &cname, open_flags)?;
        let stat = fstat_fd(fd.as_raw_fd())?;
        let file_type = stat.st_mode & libc::S_IFMT;
        let mode = stat.st_mode & 0o777;
        let stamp = stamp_from_stat(&stat);
        match file_type {
            libc::S_IFDIR => {
                walk.dirs.push(SeedDir {
                    rel_path: rel_path.clone(),
                    mode,
                });
                walk.stamps.push((abs_path.clone(), stamp));
                walk_seed_dir(fd.as_raw_fd(), &abs_path, &rel_path, depth + 1, walk)?;
                if stamp_from_stat(&fstat_fd(fd.as_raw_fd())?) != stamp {
                    return Err(io::Error::other(
                        "LETO_TEST_CACHE_SEED_HOME directory changed while reading",
                    ));
                }
            }
            libc::S_IFREG => {
                if stat.st_nlink > 1 {
                    return Err(io::Error::other(
                        "LETO_TEST_CACHE_SEED_HOME does not support hard-linked files",
                    ));
                }
                let remaining = SEED_MAX_BYTES.saturating_sub(walk.bytes);
                let mut file = File::from(fd);
                let mut buf = Vec::new();
                file.by_ref()
                    .take(remaining as u64 + 1)
                    .read_to_end(&mut buf)?;
                if buf.len() > remaining {
                    return Err(io::Error::other(
                        "LETO_TEST_CACHE_SEED_HOME exceeds size limit",
                    ));
                }
                let after = fstat_fd(file.as_raw_fd())?;
                if stamp_from_stat(&after) != stamp
                    || after.st_nlink > 1
                    || after.st_size as usize != buf.len()
                {
                    return Err(io::Error::other(
                        "LETO_TEST_CACHE_SEED_HOME file changed while reading",
                    ));
                }
                walk.bytes += buf.len();
                walk.stamps.push((abs_path, stamp));
                walk.files.push(SeedFile {
                    rel_path,
                    mode,
                    bytes: buf,
                });
            }
            _ => {
                return Err(io::Error::other(
                    "LETO_TEST_CACHE_SEED_HOME contains unsupported non-regular entry",
                ));
            }
        }
    }
    Ok(())
}

fn load_seed_home(
    store_root: &Path,
    checkout: &Path,
    stamps: &mut Vec<(PathBuf, Stamp)>,
) -> io::Result<Option<SeedHome>> {
    let aliases_raw = std::env::var_os("LETO_TEST_CACHE_HOME_ALIASES");
    let Some(seed_raw) = std::env::var_os("LETO_TEST_CACHE_SEED_HOME").filter(|v| !v.is_empty())
    else {
        if aliases_raw.as_deref().is_some_and(|v| !v.is_empty()) {
            return Err(io::Error::other(
                "LETO_TEST_CACHE_HOME_ALIASES requires LETO_TEST_CACHE_SEED_HOME",
            ));
        }
        return Ok(None);
    };
    let seed_path = PathBuf::from(&seed_raw);
    if !seed_path.is_absolute() {
        return Err(io::Error::other(
            "LETO_TEST_CACHE_SEED_HOME must be an absolute path",
        ));
    }
    let aliases = parse_home_aliases(aliases_raw.as_deref())?;
    let seed_canon = fs::canonicalize(&seed_path)?;
    // Cache store and checkout must lie outside SEED_HOME so digests, logs, and
    // source files are never walked into the seed or copied into sandbox HOME.
    let store_canon = fs::canonicalize(store_root).unwrap_or_else(|_| normalized(store_root));
    if store_canon.starts_with(&seed_canon) {
        return Err(io::Error::other(
            "LETO_TEST_CACHE_DIR must lie outside LETO_TEST_CACHE_SEED_HOME",
        ));
    }
    let checkout_canon = fs::canonicalize(checkout).unwrap_or_else(|_| normalized(checkout));
    if checkout_canon.starts_with(&seed_canon) {
        return Err(io::Error::other(
            "checkout must lie outside LETO_TEST_CACHE_SEED_HOME",
        ));
    }
    let (seed, root_id) = load_seed_home_from_dir(&seed_path, aliases, stamps)?;
    // Compare pinned root (st_dev, st_ino) against caller's HOME and aliases to avoid TOCTOU.
    let home_val = std::env::var_os("HOME").ok_or_else(|| {
        io::Error::other("HOME must be set when LETO_TEST_CACHE_SEED_HOME is set")
    })?;
    let home_meta = fs::metadata(Path::new(&home_val))?;
    if (home_meta.dev(), home_meta.ino()) != root_id {
        return Err(io::Error::other(
            "HOME must resolve to LETO_TEST_CACHE_SEED_HOME",
        ));
    }
    for alias in &seed.aliases {
        let value = std::env::var_os(alias).ok_or_else(|| {
            io::Error::other("LETO_TEST_CACHE_HOME_ALIASES variable is unset in environment")
        })?;
        let meta = fs::metadata(Path::new(&value))?;
        if (meta.dev(), meta.ino()) != root_id {
            return Err(io::Error::other(
                "LETO_TEST_CACHE_HOME_ALIASES variable does not resolve to LETO_TEST_CACHE_SEED_HOME",
            ));
        }
    }
    Ok(Some(seed))
}

fn load_seed_home_from_dir(
    seed_path: &Path,
    aliases: Vec<OsString>,
    stamps: &mut Vec<(PathBuf, Stamp)>,
) -> io::Result<(SeedHome, (u64, u64))> {
    let cpath = CString::new(seed_path.as_os_str().as_bytes())
        .map_err(|_| io::Error::other("invalid LETO_TEST_CACHE_SEED_HOME path"))?;
    // Pin the seed root with O_NOFOLLOW | O_DIRECTORY so the root itself cannot be a symlink.
    let root_fd = openat_nofollow(libc::AT_FDCWD, &cpath, libc::O_RDONLY | libc::O_DIRECTORY)?;
    let root_stat = fstat_fd(root_fd.as_raw_fd())?;
    let root_id = (root_stat.st_dev, root_stat.st_ino);
    let root_stamp = stamp_from_stat(&root_stat);
    let root_mode = root_stat.st_mode & 0o777;
    let mut walk = SeedWalk {
        dirs: Vec::new(),
        files: Vec::new(),
        stamps: vec![(seed_path.to_path_buf(), root_stamp)],
        entries: 0,
        bytes: 0,
    };
    walk_seed_dir(root_fd.as_raw_fd(), seed_path, Path::new(""), 0, &mut walk)?;
    if stamp_from_stat(&fstat_fd(root_fd.as_raw_fd())?) != root_stamp {
        return Err(io::Error::other(
            "LETO_TEST_CACHE_SEED_HOME root changed while reading",
        ));
    }
    let mut hash = blake3::Hasher::new_derive_key("leto test cache seed home v1");
    field(&mut hash, &(root_mode as u64).to_le_bytes());
    field(&mut hash, &(aliases.len() as u64).to_le_bytes());
    for alias in &aliases {
        field(&mut hash, alias.as_bytes());
    }
    field(&mut hash, &(walk.dirs.len() as u64).to_le_bytes());
    for dir in &walk.dirs {
        field(&mut hash, b"D");
        field(&mut hash, dir.rel_path.as_os_str().as_bytes());
        field(&mut hash, &(dir.mode as u64).to_le_bytes());
    }
    field(&mut hash, &(walk.files.len() as u64).to_le_bytes());
    for file in &walk.files {
        field(&mut hash, b"F");
        field(&mut hash, file.rel_path.as_os_str().as_bytes());
        field(&mut hash, &(file.mode as u64).to_le_bytes());
        field(&mut hash, &file.bytes);
    }
    stamps.extend(walk.stamps);
    Ok((
        SeedHome {
            digest: hash.finalize(),
            aliases,
            root_mode,
            dirs: walk.dirs,
            files: walk.files,
        },
        root_id,
    ))
}

fn validate_elf(binary: &Path) -> io::Result<bool> {
    let unsupported = || io::Error::other("unsupported test harness ELF or loader");
    let file = File::open(binary)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.mode() & 0o6000 != 0 {
        return Err(unsupported());
    }
    let mut header = [0; 64];
    file.read_exact_at(&mut header, 0)?;
    if &header[..6] != b"\x7fELF\x02\x01"
        || u16_at(&header, 18) != 62
        || u16_at(&header, 54) != 56
        || u16_at(&header, 56) > 256
    {
        return Err(unsupported());
    }
    let mut dynamic = false;
    for index in 0..u64::from(u16_at(&header, 56)) {
        let mut program = [0; 56];
        let offset = u64_at(&header, 32)
            .checked_add(index * 56)
            .ok_or_else(unsupported)?;
        file.read_exact_at(&mut program, offset)?;
        let offset = u64_at(&program, 8);
        let size = u64_at(&program, 32);
        match u32::from_le_bytes(program[..4].try_into().unwrap()) {
            3 => {
                let mut interp = [0; 128];
                let length = usize::try_from(size)
                    .ok()
                    .filter(|&s| s <= interp.len())
                    .ok_or_else(unsupported)?;
                file.read_exact_at(&mut interp[..length], offset)?;
                if interp[..length].strip_suffix(b"\0") != Some(LOADER.as_bytes()) {
                    return Err(unsupported());
                }
                dynamic = true;
            }
            2 => {
                if size > 65536 {
                    return Err(unsupported());
                }
                let mut entries = vec![0; size as usize];
                file.read_exact_at(&mut entries, offset)?;
                for entry in entries.chunks_exact(16) {
                    match u64_at(entry, 0) {
                        0 => break,
                        0x6fff_fefb | 0x6fff_fefc => return Err(unsupported()),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(dynamic)
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn config_stamp(path: &Path) -> io::Result<Option<String>> {
    match Stamp::read(path) {
        Ok(stamp) => Ok(Some(stamp.id())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn loader_environment(
    env: impl IntoIterator<Item = (OsString, OsString)>,
) -> BTreeMap<OsString, OsString> {
    env.into_iter()
        .filter(|(name, _)| {
            matches!(
                name.to_str(),
                Some("LD_LIBRARY_PATH" | "LD_HWCAP_MASK" | "LD_ORIGIN_PATH" | "GLIBC_TUNABLES")
            )
        })
        .collect()
}

fn check_loader_restrictions() -> io::Result<()> {
    if std::env::var_os("LD_AUDIT").is_some_and(|v| !v.is_empty())
        || fs::metadata("/etc/ld.so.preload").is_ok_and(|m| m.len() != 0)
    {
        return Err(io::Error::other(
            "cannot cache with loader audit or system preload",
        ));
    }
    Ok(())
}

fn closure(
    root: &Path,
    binary: &Path,
    digest: blake3::Hash,
    cwd: &Path,
    loader_env: &BTreeMap<OsString, OsString>,
    write_memo: bool,
) -> io::Result<Vec<PathBuf>> {
    // Let the system loader resolve transitive RUNPATH, hwcaps and the cache in its normal order.
    check_loader_restrictions()?;
    let mut context = blake3::Hasher::new();
    field(&mut context, b"loader-list-v1");
    field(&mut context, digest.as_bytes());
    field(&mut context, binary.as_os_str().as_bytes());
    field(&mut context, cwd.as_os_str().as_bytes());
    for (name, value) in loader_env {
        field(&mut context, name.as_bytes());
        field(&mut context, value.as_bytes());
    }
    for path in LOADER_CONFIG.iter().copied().chain([LOADER]) {
        field(
            &mut context,
            config_stamp(Path::new(path))?
                .unwrap_or_default()
                .as_bytes(),
        );
    }
    let memo = root
        .join("closures")
        .join(context.finalize().to_hex().as_str());
    if let Ok(bytes) = fs::read(&memo)
        && let Ok((libraries, watches)) =
            serde_json::from_slice::<(Vec<Vec<u8>>, Vec<(Vec<u8>, String)>)>(&bytes)
        && watches.iter().all(|(path, stamp)| {
            Stamp::read(Path::new(OsStr::from_bytes(path))).is_ok_and(|seen| seen.id() == *stamp)
        })
    {
        return Ok(libraries
            .into_iter()
            .map(|path| OsString::from_vec(path).into())
            .collect());
    }

    if !validate_elf(binary)? {
        return Ok(Vec::new());
    }
    let meta = fs::metadata(LOADER)?;
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "system dynamic loader is writable or untrusted",
        ));
    }
    let output = Command::new(LOADER)
        .arg("--list")
        .arg(binary)
        .env_clear()
        .envs(loader_env)
        .env("LD_DEBUG", "libs")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "system loader could not resolve the test harness",
        ));
    }
    let mut objects = BTreeSet::from([PathBuf::from(LOADER)]);
    let mut watched = BTreeSet::new();
    for line in output.stdout.split(|&b| b == b'\n') {
        let line = line.trim_ascii();
        if line.is_empty() || line.starts_with(b"linux-vdso.so.") {
            continue;
        }
        let end = line
            .windows(4)
            .rposition(|w| w == b" (0x")
            .ok_or_else(|| io::Error::other("unresolved or unrecognized shared object"))?;
        let name = &line[..end];
        let name = name
            .windows(4)
            .position(|w| w == b" => ")
            .map_or(name, |i| &name[i + 4..]);
        let path = cwd.join(OsStr::from_bytes(name));
        objects.insert(path);
    }
    for line in output.stderr.split(|&b| b == b'\n') {
        if let Some(i) = line.windows(12).position(|w| w == b"trying file=") {
            let candidate = cwd.join(OsStr::from_bytes(line[i + 12..].trim_ascii_end()));
            if let Some(dir) = candidate
                .parent()
                .and_then(|dir| dir.ancestors().find(|p| p.is_dir()))
            {
                watched.insert(dir.to_path_buf());
            }
        }
    }
    watched.extend(objects.iter().cloned());
    let stamp = watched
        .iter()
        .map(|path| Ok((path.as_os_str().as_bytes(), Stamp::read(path)?.id())))
        .collect::<io::Result<Vec<_>>>()?;
    let libraries: Vec<_> = objects
        .iter()
        .map(|path| path.as_os_str().as_bytes())
        .collect();
    if write_memo {
        store::replace(&memo, &serde_json::to_vec(&(libraries, stamp))?)?;
    }
    Ok(objects.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn environment(base: &str, noise: &str) -> FilteredEnv {
        let env = json!({
            "CARGO_MANIFEST_DIR": format!("{base}/crate"), "NEXTEST_WORKSPACE_ROOT": base,
            "CARGO_PKG_NAME": "toy", "NEXTEST_RUN_ID": noise, "NEXTEST_TEST_GLOBAL_SLOT": noise,
            "TMPDIR": noise, "FAIRFILL_FOO": "setting", "UNLISTED": noise,
        });
        filtered_env(
            env.as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.into(), v.as_str().unwrap().into())),
            "FAIRFILL_*,TMPDIR,NEXTEST_*",
            &[base.into()],
            &[],
        )
    }

    #[test]
    fn keys_frame_arguments_and_include_only_selected_environment() {
        let en = environment("/first", "a");
        assert_eq!(en, environment("/other", "b"));
        assert_eq!(en.vars.len(), 4);
        assert_eq!(en.vars[OsStr::new("CARGO_MANIFEST_DIR")], "./crate");
        assert_eq!(en.vars[OsStr::new("NEXTEST_WORKSPACE_ROOT")], "./");
        assert_ne!(en, environment("/longer", "a"));
        assert_eq!(
            based_path(
                OsStr::new("/base/sub/./file"),
                &["/base".into(), "/base/sub".into()]
            ),
            "./file"
        );
        assert_eq!(
            based_path(OsStr::new("/base-other/file"), &["/base".into()]),
            "/base-other/file"
        );

        let profile = blake3::hash(b"profile");
        let binary = blake3::hash(b"binary");
        let topo = blake3::hash(b"topo");
        let path = PathBuf::from("/lib/libc.so");
        let libraries = [(&path, blake3::hash(b"library"))];
        let args = [OsString::from_vec(vec![b'a', 0xff]), "bc".into()];
        let key = compose(
            profile, binary, &libraries, &args, &en, b"kernel", topo, None,
        );
        assert_ne!(
            key,
            compose(
                profile,
                binary,
                &libraries,
                &["a".into(), OsString::from_vec(vec![0xff, b'b', b'c'])],
                &en,
                b"kernel",
                topo,
                None
            )
        );
        assert_ne!(
            key,
            compose(
                profile, binary, &libraries, &args, &en, b"other", topo, None
            )
        );
        assert_ne!(
            key,
            compose(
                profile,
                binary,
                &libraries,
                &args,
                &en,
                b"kernel",
                blake3::hash(b"other-topo"),
                None
            )
        );
        assert_ne!(
            key,
            compose(
                profile,
                binary,
                &libraries,
                &args,
                &en,
                b"kernel",
                topo,
                Some(blake3::hash(b"seed"))
            )
        );
        assert_ne!(
            key,
            compose(profile, binary, &[], &args, &en, b"kernel", topo, None)
        );
        assert_ne!(
            key,
            compose(
                binary, binary, &libraries, &args, &en, b"kernel", topo, None
            )
        );
        assert_ne!(
            key,
            compose(
                profile, profile, &libraries, &args, &en, b"kernel", topo, None
            )
        );
        let mut changed = en.clone();
        changed.vars.insert("FAIRFILL_FOO".into(), "new".into());
        assert_ne!(
            key,
            compose(
                profile, binary, &libraries, &args, &changed, b"kernel", topo, None
            )
        );
    }

    #[test]
    fn seed_home_hashes_deterministically_rejects_symlinks_and_materializes() -> io::Result<()> {
        let scratch = crate::sandbox::Temp::new(Path::new(env!("CARGO_MANIFEST_DIR")))?;
        let seed_a = scratch.0.join("seed-a");
        let seed_b = scratch.0.join("seed-b");
        for root in [&seed_a, &seed_b] {
            fs::create_dir_all(root.join("sub"))?;
            fs::write(root.join("sub/cfg.json"), b"{\"ok\":true}\n")?;
            fs::set_permissions(root.join("sub/cfg.json"), fs::Permissions::from_mode(0o640))?;
            fs::set_permissions(root.join("sub"), fs::Permissions::from_mode(0o750))?;
            fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        }
        let mut stamps_a = Vec::new();
        let mut stamps_b = Vec::new();
        let (a, _) = load_seed_home_from_dir(
            &seed_a,
            vec![OsString::from("MARKETS_FIXTURE_HOME")],
            &mut stamps_a,
        )?;
        let (b, _) = load_seed_home_from_dir(
            &seed_b,
            vec![OsString::from("MARKETS_FIXTURE_HOME")],
            &mut stamps_b,
        )?;
        assert_eq!(a.digest, b.digest);
        assert_eq!(stamps_a.len(), 3);

        // Changing content or alias changes the seed digest.
        fs::write(seed_b.join("sub/cfg.json"), b"{\"ok\":false}\n")?;
        let (c, _) = load_seed_home_from_dir(
            &seed_b,
            vec![OsString::from("MARKETS_FIXTURE_HOME")],
            &mut Vec::new(),
        )?;
        assert_ne!(a.digest, c.digest);

        let (diff_alias, _) =
            load_seed_home_from_dir(&seed_a, vec![OsString::from("OTHER_HOME")], &mut Vec::new())?;
        assert_ne!(a.digest, diff_alias.digest);

        // Materialization reproduces exact bytes and permissions.
        let dest = scratch.0.join("materialized");
        a.materialize(&dest)?;
        assert_eq!(fs::read(dest.join("sub/cfg.json"))?, b"{\"ok\":true}\n");
        assert_eq!(
            fs::metadata(dest.join("sub/cfg.json"))?.mode() & 0o777,
            0o640
        );

        // Hard-linked regular files inside seed home are rejected fail-closed.
        let hardlink_seed = scratch.0.join("seed-hardlink");
        fs::create_dir(&hardlink_seed)?;
        fs::write(hardlink_seed.join("a.txt"), b"same")?;
        fs::hard_link(hardlink_seed.join("a.txt"), hardlink_seed.join("b.txt"))?;
        assert!(load_seed_home_from_dir(&hardlink_seed, vec![], &mut Vec::new()).is_err());

        // Symlinks inside seed home are rejected fail-closed.
        std::os::unix::fs::symlink("/etc/passwd", seed_a.join("link"))?;
        assert!(load_seed_home_from_dir(&seed_a, vec![], &mut Vec::new()).is_err());

        // Symlink as seed root is also rejected.
        let link_root = scratch.0.join("link-root");
        std::os::unix::fs::symlink(&seed_b, &link_root)?;
        assert!(load_seed_home_from_dir(&link_root, vec![], &mut Vec::new()).is_err());

        // Reserved alias names are rejected.
        for bad in [
            "HOME",
            "TMPDIR",
            "PATH",
            "LD_PRELOAD",
            "CARGO_HOME",
            "NEXTEST_RUN_ID",
            "LETO_TEST_CACHE_DIR",
            "A=B",
            "",
        ] {
            assert!(parse_home_aliases(Some(OsStr::new(bad))).is_err() || bad.is_empty());
        }
        assert!(parse_home_aliases(Some(OsStr::new("FOO,"))).is_err());
        assert_eq!(
            parse_home_aliases(Some(OsStr::new("MARKETS_FIXTURE_HOME,CUSTOM_HOME")))?,
            vec![
                OsString::from("CUSTOM_HOME"),
                OsString::from("MARKETS_FIXTURE_HOME")
            ]
        );
        Ok(())
    }

    #[test]
    fn host_topology_collects_cleanly() -> io::Result<()> {
        let topo = collect_topology()?;
        assert_eq!(topo.digest, collect_topology()?.digest);
        Ok(())
    }
}
