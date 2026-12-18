use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use libc as c;
use serde_json::{Value, json};

use crate::process;

pub const PROFILE: &str = "linux-x86_64-observer-v4:binary,closure,ld-cache,proc,cgroup,null-rw,urandom,tmp,ancestor-lookups,sysfs-topo,owned-memfd";
const AT_CWD: i32 = c::AT_FDCWD;

#[derive(Clone, Copy)]
enum Decode {
    Open,
    Creat,
    OpenAt,
    OpenAt2,
    Metadata,
    MetadataAt,
    MetadataFd,
    Read,
    ReadFd,
    ListFd,
    Write,
    WriteAt,
    WriteFd,
    Truncate,
    Ftruncate,
    Rename,
    RenameAt,
    Link,
    LinkAt,
    Symlink,
    SymlinkAt,
    Socket,
    Address,
    SendTo,
    Exec,
    ExecAt,
    Process,
    MemfdCreate,
    Other,
}

use Decode::*;

const SYSCALLS: &[(c::c_long, Decode)] = &[
    (c::SYS_open, Open),
    (c::SYS_creat, Creat),
    (c::SYS_openat, OpenAt),
    (c::SYS_openat2, OpenAt2),
    (c::SYS_stat, Metadata),
    (c::SYS_lstat, Metadata),
    (c::SYS_fstat, MetadataFd),
    (c::SYS_newfstatat, MetadataAt),
    (c::SYS_statx, MetadataAt),
    (c::SYS_statfs, Read),
    (c::SYS_fstatfs, ReadFd),
    (c::SYS_access, Metadata),
    (c::SYS_faccessat, MetadataAt),
    (c::SYS_faccessat2, MetadataAt),
    (c::SYS_readlink, Metadata),
    (c::SYS_readlinkat, MetadataAt),
    (c::SYS_getdents, ListFd),
    (c::SYS_getdents64, ListFd),
    (c::SYS_chdir, Metadata),
    (c::SYS_fchdir, MetadataFd),
    (c::SYS_getxattr, Read),
    (c::SYS_lgetxattr, Read),
    (c::SYS_fgetxattr, ReadFd),
    (c::SYS_listxattr, Read),
    (c::SYS_llistxattr, Read),
    (c::SYS_flistxattr, ReadFd),
    (c::SYS_unlink, Write),
    (c::SYS_unlinkat, WriteAt),
    (c::SYS_mkdir, Write),
    (c::SYS_mkdirat, WriteAt),
    (c::SYS_rmdir, Write),
    (c::SYS_mknod, Write),
    (c::SYS_mknodat, WriteAt),
    (c::SYS_chmod, Write),
    (c::SYS_fchmod, WriteFd),
    (c::SYS_fchmodat, WriteAt),
    (c::SYS_fchmodat2, WriteAt),
    (c::SYS_chown, Write),
    (c::SYS_lchown, Write),
    (c::SYS_fchown, WriteFd),
    (c::SYS_fchownat, WriteAt),
    (c::SYS_truncate, Truncate),
    (c::SYS_ftruncate, Ftruncate),
    (c::SYS_utime, Write),
    (c::SYS_utimes, Write),
    (c::SYS_futimesat, WriteAt),
    (c::SYS_utimensat, WriteAt),
    (c::SYS_setxattr, Write),
    (c::SYS_lsetxattr, Write),
    (c::SYS_fsetxattr, WriteFd),
    (c::SYS_removexattr, Write),
    (c::SYS_lremovexattr, Write),
    (c::SYS_fremovexattr, WriteFd),
    (c::SYS_rename, Rename),
    (c::SYS_renameat, RenameAt),
    (c::SYS_renameat2, RenameAt),
    (c::SYS_link, Link),
    (c::SYS_linkat, LinkAt),
    (c::SYS_symlink, Symlink),
    (c::SYS_symlinkat, SymlinkAt),
    (c::SYS_socket, Socket),
    (c::SYS_connect, Address),
    (c::SYS_bind, Address),
    (c::SYS_sendto, SendTo),
    (c::SYS_execve, Exec),
    (c::SYS_execveat, ExecAt),
    (c::SYS_fork, Process),
    (c::SYS_vfork, Process),
    (c::SYS_clone, Process),
    (c::SYS_clone3, Process),
    (c::SYS_memfd_create, MemfdCreate),
    (c::SYS_io_uring_setup, Other),
    (c::SYS_open_by_handle_at, Other),
    (c::SYS_name_to_handle_at, Other),
];

pub fn filter() -> Vec<c::sock_filter> {
    const LOAD: u16 = 0x20;
    const EQUAL: u16 = 0x15;
    const RETURN: u16 = 0x06;
    let stmt = |code, k| c::sock_filter {
        code,
        jt: 0,
        jf: 0,
        k,
    };
    let eq = |k, jt, jf| c::sock_filter {
        code: EQUAL,
        jt,
        jf,
        k,
    };
    let mut code = vec![
        stmt(LOAD, 4),         // seccomp_data.arch
        eq(0xc000_003e, 1, 0), // AUDIT_ARCH_X86_64
        stmt(RETURN, c::SECCOMP_RET_ALLOW),
        stmt(LOAD, 0), // seccomp_data.nr
    ];
    for (index, (number, _)) in SYSCALLS.iter().enumerate() {
        code.push(eq(*number as u32, 0, 1));
        code.push(stmt(RETURN, c::SECCOMP_RET_TRACE | index as u32));
    }
    code.push(stmt(RETURN, c::SECCOMP_RET_ALLOW));
    code
}

pub fn install() -> io::Result<()> {
    install_filter(filter())
}

pub fn install_filter(mut code: Vec<c::sock_filter>) -> io::Result<()> {
    let mut program = c::sock_fprog {
        len: code.len() as u16,
        filter: code.as_mut_ptr(),
    };
    // SAFETY: the kernel copies the initialized BPF instructions during prctl.
    if unsafe {
        c::prctl(c::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0
            || c::prctl(c::PR_SET_SECCOMP, c::SECCOMP_MODE_FILTER, &mut program) < 0
    } {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn ptrace(operation: c::c_uint, pid: c::pid_t, data: *mut c::c_void) -> io::Result<()> {
    // SAFETY: these ptrace operations use a zero address. Callers provide
    // initialized buffers or the integer-valued data prescribed by ptrace.
    if unsafe { c::ptrace(operation, pid, std::ptr::null::<c::c_void>(), data) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn attach(pid: c::pid_t) -> io::Result<()> {
    let options = c::PTRACE_O_TRACESECCOMP
        | c::PTRACE_O_TRACESYSGOOD
        | c::PTRACE_O_TRACECLONE
        | c::PTRACE_O_TRACEVFORK
        | c::PTRACE_O_TRACEFORK
        | c::PTRACE_O_TRACEEXEC
        | c::PTRACE_O_EXITKILL;
    ptrace(c::PTRACE_SEIZE, pid, options as usize as *mut _)
}

fn message(pid: c::pid_t) -> io::Result<usize> {
    let mut data: c::c_ulong = 0;
    ptrace(
        c::PTRACE_GETEVENTMSG,
        pid,
        (&mut data as *mut c::c_ulong).cast(),
    )?;
    Ok(data as usize)
}

fn seccomp_stop(pid: c::pid_t) -> io::Result<(usize, u64, [u64; 6])> {
    // SAFETY: the kernel copies syscall information into our initialized buffer.
    let mut info: c::ptrace_syscall_info = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info);
    let count = unsafe { c::ptrace(c::PTRACE_GET_SYSCALL_INFO, pid, size, &mut info) };
    let min_bytes = std::mem::offset_of!(c::ptrace_syscall_info, u)
        + std::mem::offset_of!(c::__c_anonymous_ptrace_syscall_info_seccomp, ret_data)
        + std::mem::size_of::<u32>();
    if count >= min_bytes as c::c_long && info.op == c::PTRACE_SYSCALL_INFO_SECCOMP {
        // SAFETY: the kernel tagged the union as a complete seccomp stop.
        let call = unsafe { info.u.seccomp };
        return Ok((call.ret_data as usize, info.instruction_pointer, call.args));
    }
    let regs = registers(pid)?;
    Ok((
        message(pid)?,
        regs.rip,
        [regs.rdi, regs.rsi, regs.rdx, regs.r10, regs.r8, regs.r9],
    ))
}

fn registers(pid: c::pid_t) -> io::Result<c::user_regs_struct> {
    // SAFETY: integer registers can be initialized to zero before GETREGS fills them.
    let mut regs: c::user_regs_struct = unsafe { std::mem::zeroed() };
    ptrace(
        c::PTRACE_GETREGS,
        pid,
        (&mut regs as *mut c::user_regs_struct).cast(),
    )?;
    Ok(regs)
}

pub struct Rules {
    pub checkout: PathBuf,
    pub temp: PathBuf,
    pub binary: PathBuf,
    pub libraries: Vec<PathBuf>,
    pub sysfs_files: BTreeSet<PathBuf>,
    pub sysfs_dirs: BTreeSet<PathBuf>,
    pub sysfs_lookups: BTreeSet<PathBuf>,
    pub absent_sysfs: BTreeSet<PathBuf>,
}

impl Rules {
    pub fn canonicalize(&mut self) {
        for path in [&mut self.checkout, &mut self.temp, &mut self.binary]
            .into_iter()
            .chain(self.libraries.iter_mut())
        {
            if let Ok(real) = path.canonicalize() {
                *path = real;
            }
        }
    }

    fn is_ancestor(&self, path: &Path) -> bool {
        path == Path::new("/")
            || (path != self.checkout && self.checkout.starts_with(path))
            || (path != self.temp && self.temp.starts_with(path))
    }
}

fn is_indexed_component(name: &std::ffi::OsStr, prefix: &str) -> bool {
    name.to_str().is_some_and(|s| {
        s.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn is_allowed_sysfs_read(resolved: &Path, kind: PathAccess, rules: &Rules) -> bool {
    if kind == Mutate {
        return false;
    }
    if resolved.starts_with("/sys/fs/cgroup") {
        return true;
    }
    if kind == Lookup
        && matches!(
            resolved.to_str(),
            Some("/sys" | "/sys/devices" | "/sys/devices/system" | "/sys/class")
        )
    {
        return true;
    }
    // Allow Lookup, ReadContent, and ListDirectory on the four permitted topology dir roots
    // so open(dir, O_RDONLY) without O_DIRECTORY works cleanly.
    if matches!(
        resolved.to_str(),
        Some(
            "/sys/devices/system/cpu"
                | "/sys/devices/system/node"
                | "/sys/class/net"
                | "/sys/class/nvme"
        )
    ) {
        return true;
    }
    if let Ok(rel) = resolved.strip_prefix("/sys/devices/system/cpu") {
        let mut parts = rel.components();
        let Some(first) = parts.next() else {
            return true;
        };
        let first_os = first.as_os_str();
        if matches!(
            first_os.to_str(),
            Some("online" | "possible" | "present" | "isolated" | "kernel_max")
        ) {
            return parts.next().is_none() && matches!(kind, Lookup | ReadContent);
        }
        if first_os == "smt" {
            return match parts.next() {
                None => kind == Lookup,
                Some(attr) => {
                    parts.next().is_none()
                        && matches!(attr.as_os_str().to_str(), Some("active" | "control"))
                        && matches!(kind, Lookup | ReadContent)
                }
            };
        }
        if is_indexed_component(first_os, "cpu") {
            return match parts.next() {
                None => kind == Lookup,
                Some(sub) => match sub.as_os_str().to_str() {
                    Some("online") => {
                        parts.next().is_none() && matches!(kind, Lookup | ReadContent)
                    }
                    Some("topology" | "cache") => true,
                    _ => false,
                },
            };
        }
        return false;
    }
    if let Ok(rel) = resolved.strip_prefix("/sys/devices/system/node") {
        let mut parts = rel.components();
        let Some(first) = parts.next() else {
            return true;
        };
        let first_os = first.as_os_str();
        if matches!(
            first_os.to_str(),
            Some("online" | "possible" | "has_cpu" | "has_memory" | "has_normal_memory")
        ) {
            return parts.next().is_none() && matches!(kind, Lookup | ReadContent);
        }
        if is_indexed_component(first_os, "node") {
            return match parts.next() {
                None => kind == Lookup,
                Some(attr) => {
                    parts.next().is_none()
                        && matches!(
                            attr.as_os_str().to_str(),
                            Some("cpulist" | "cpumap" | "distance" | "meminfo")
                        )
                        && matches!(kind, Lookup | ReadContent)
                }
            };
        }
        return false;
    }
    if matches!(
        resolved.to_str(),
        Some(
            "/sys/kernel/mm/transparent_hugepage/enabled"
                | "/sys/kernel/mm/transparent_hugepage/defrag"
        )
    ) {
        return matches!(kind, Lookup | ReadContent);
    }
    if matches!(kind, Lookup | ReadContent) && rules.sysfs_files.contains(resolved) {
        return true;
    }
    if rules.sysfs_dirs.contains(resolved) {
        return true;
    }
    if kind == Lookup && rules.sysfs_lookups.contains(resolved) {
        return true;
    }
    false
}

fn is_allowed_absent_system(path: &Path, resolved: &Path, kind: PathAccess, rules: &Rules) -> bool {
    if kind == Mutate {
        return false;
    }
    resolved.starts_with("/proc")
        || resolved.starts_with("/sys/fs/cgroup")
        || is_allowed_sysfs_read(resolved, kind, rules)
        || rules.absent_sysfs.contains(path)
        || rules.absent_sysfs.contains(resolved)
}

fn is_memfd_link(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.starts_with(b"/memfd:") && bytes.ends_with(b" (deleted)") && !bytes[1..].contains(&b'/')
}

fn fd_identity(pid: c::pid_t, fd: i32) -> Option<(u64, u64)> {
    let meta = fs::metadata(format!("/proc/{pid}/fd/{fd}")).ok()?;
    Some((meta.dev(), meta.ino()))
}

fn opened_is_ancestor_dir(pid: c::pid_t, result: i64, rules: &Rules) -> bool {
    if pid <= 0 || result < 0 {
        return false;
    }
    let fd_link = format!("/proc/{pid}/fd/{result}");
    // Verify the descriptor actually opened by the kernel to avoid pathname TOCTOU.
    fs::metadata(&fd_link).is_ok_and(|meta| meta.is_dir())
        && fs::read_link(&fd_link)
            .ok()
            .is_some_and(|target| rules.is_ancestor(&target))
}

#[derive(Default)]
struct Trace {
    checkout_reads: BTreeSet<String>,
    system_reads: BTreeSet<String>,
    other_reads: BTreeSet<String>,
    outside_writes: BTreeSet<String>,
    absent_probes: BTreeSet<String>,
    loader_probes: BTreeSet<String>,
    ancestor_lookups: BTreeSet<String>,
    sockets: BTreeSet<(i32, Option<bool>)>,
    executables: BTreeSet<String>,
    owned_memfds: HashSet<(u64, u64)>,
    files: bool,
    exec: bool,
    network: bool,
    reason: Option<&'static str>,
    budget: usize,
    loader_budget: usize,
    system_budget: usize,
    truncated: bool,
    denied: bool,
}

impl Trace {
    fn new() -> Self {
        Self {
            budget: 900,
            loader_budget: 240,
            system_budget: 500,
            ..Self::default()
        }
    }

    fn record_path(&mut self, access: Access, result: i64, rules: &Rules) {
        if [c::EACCES, c::EPERM, c::EXDEV]
            .iter()
            .any(|&errno| result == -i64::from(errno))
        {
            self.denied = true;
            self.reason.get_or_insert("sandbox access denied");
        }
        if access.owned_memfd {
            return;
        }
        let path = access.path;
        let absent = result == -i64::from(c::ENOENT) || result == -i64::from(c::ENOTDIR);
        let proc_path = ["/proc/self", "/proc/thread-self"]
            .iter()
            .find_map(|prefix| {
                path.strip_prefix(prefix)
                    .ok()
                    .map(|tail| PathBuf::from(format!("/proc/{}", access.pid)).join(tail))
            });
        let resolved = resolve(proc_path.as_deref().unwrap_or(&path));
        if resolved.starts_with(&rules.temp) {
            return;
        }
        let ancestor_lookup = !absent
            && rules.is_ancestor(&resolved)
            && if access.is_open {
                matches!(access.kind, Lookup | ReadContent)
                    && opened_is_ancestor_dir(access.pid, result, rules)
            } else {
                access.kind == Lookup
            };
        if ancestor_lookup {
            insert(
                &mut self.ancestor_lookups,
                &resolved.to_string_lossy(),
                &mut self.budget,
                &mut self.truncated,
            );
            return;
        }
        let display = path
            .strip_prefix(&rules.checkout)
            .ok()
            .map(|p| Path::new(".").join(p));
        let text = display.as_deref().unwrap_or(&path).to_string_lossy();
        if access.loader
            && matches!(access.kind, Lookup | ReadContent)
            && (absent || resolved.is_dir())
        {
            let paths = if absent {
                &mut self.absent_probes
            } else {
                &mut self.loader_probes
            };
            insert(paths, &text, &mut self.loader_budget, &mut self.truncated);
            return;
        }
        if absent {
            insert(
                &mut self.absent_probes,
                &text,
                &mut self.budget,
                &mut self.truncated,
            );
        }
        let in_checkout = resolved.starts_with(&rules.checkout);
        let system = [
            "/etc", "/usr", "/lib", "/lib64", "/proc", "/sys", "/dev", "/run",
        ]
        .iter()
        .any(|base| resolved.starts_with(base));
        if access.kind == Mutate {
            if access.dev_null_write_ok && resolved == Path::new("/dev/null") {
                insert(
                    &mut self.system_reads,
                    &text,
                    &mut self.system_budget,
                    &mut self.truncated,
                );
                return;
            }
            if in_checkout || !resolved.starts_with(&rules.temp) {
                self.reason.get_or_insert("write outside TMPDIR");
                insert(
                    &mut self.outside_writes,
                    &text,
                    &mut self.budget,
                    &mut self.truncated,
                );
            }
        } else if resolved == rules.binary
            || rules.libraries.contains(&resolved)
            || Path::new("/etc/ld.so.cache") == resolved
            || resolved == Path::new("/dev/null")
            || resolved == Path::new("/dev/urandom")
            || resolved.starts_with("/proc")
            || is_allowed_sysfs_read(&resolved, access.kind, rules)
            || (absent && is_allowed_absent_system(&path, &resolved, access.kind, rules))
        {
            if system && !absent {
                insert(
                    &mut self.system_reads,
                    &text,
                    &mut self.system_budget,
                    &mut self.truncated,
                );
            }
        } else if in_checkout {
            self.files = true;
            if !absent {
                insert(
                    &mut self.checkout_reads,
                    &text,
                    &mut self.budget,
                    &mut self.truncated,
                );
            }
        } else if !resolved.starts_with(&rules.temp) {
            self.reason
                .get_or_insert("read outside checkout and allowed system paths");
            if !absent {
                // Keep disallowed system reads in `other_reads` so allowed `/proc` reads
                // never exhaust the diagnostic budget for impure paths.
                insert(
                    &mut self.other_reads,
                    &text,
                    &mut self.budget,
                    &mut self.truncated,
                );
            }
        }
    }

    fn socket(&mut self, family: i32, loopback: Option<bool>) {
        self.network = true;
        if self.sockets.len() < 12 || self.sockets.contains(&(family, loopback)) {
            self.sockets.insert((family, loopback));
        } else {
            self.truncated = true;
        }
    }

    fn executable(&mut self, path: Option<&Path>) {
        self.exec = true;
        if let Some(path) = path {
            insert(
                &mut self.executables,
                &path.to_string_lossy(),
                &mut self.budget,
                &mut self.truncated,
            );
        }
    }

    fn evidence(&self, filtered: bool) -> Value {
        if !filtered {
            return json!("unavailable");
        }
        let class = if self.network {
            "network"
        } else if self.exec {
            "exec"
        } else if self.reason.is_some() {
            "other"
        } else if self.files {
            "files"
        } else {
            "pure"
        };
        let sockets: Vec<_> = self
            .sockets
            .iter()
            .map(|(family, loopback)| json!({"family": family, "loopback": loopback}))
            .collect();
        json!({
            "class": class, "reason": self.reason,
            "checkout_reads": self.checkout_reads, "system_reads": self.system_reads,
            "other_reads": self.other_reads, "outside_writes": self.outside_writes,
            "absent_probes": self.absent_probes, "loader_probes": self.loader_probes, "sockets": sockets,
            "ancestor_lookups": self.ancestor_lookups,
            "executables": self.executables, "truncated": self.truncated,
        })
    }
}

fn insert(set: &mut BTreeSet<String>, value: &str, budget: &mut usize, truncated: &mut bool) {
    if set.contains(value) {
        return;
    }
    let size = serde_json::to_string(value).unwrap().len() + 1;
    if let Some(remaining) = budget.checked_sub(size) {
        *budget = remaining;
        set.insert(value.to_owned());
    } else {
        *truncated = true;
    }
}

fn resolve(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    for parent in path.ancestors().skip(1) {
        if let Ok(real) = parent.canonicalize()
            && let Ok(tail) = path.strip_prefix(parent)
        {
            return real.join(tail);
        }
    }
    path.to_path_buf()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathAccess {
    Lookup,
    ReadContent,
    ListDirectory,
    Mutate,
}

use PathAccess::*;

struct Access {
    pid: c::pid_t,
    path: PathBuf,
    kind: PathAccess,
    loader: bool,
    is_open: bool,
    dev_null_write_ok: bool,
    owned_memfd: bool,
}

enum Pending {
    Paths(Vec<Access>),
    MemfdCreate,
}

fn read_memory(pid: c::pid_t, address: u64, bytes: &mut [u8]) -> io::Result<usize> {
    let local = c::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let remote = c::iovec {
        iov_base: address as usize as *mut _,
        iov_len: bytes.len(),
    };
    // SAFETY: local points to a valid writable slice. The kernel reads
    // remote addresses in the tracee and checks accessibility.
    let length = unsafe { c::process_vm_readv(pid, &local, 1, &remote, 1, 0) };
    if length <= 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(length as usize)
}

fn cstring(pid: c::pid_t, address: u64) -> io::Result<OsString> {
    let mut path = Vec::new();
    while path.len() < 4096 {
        let at = address
            .checked_add(path.len() as u64)
            .ok_or_else(|| io::Error::other("invalid address"))?;
        let mut chunk = [0; 256];
        // A path can end immediately before a guard page.
        let size = chunk.len().min(4096 - at as usize % 4096);
        let length = read_memory(pid, at, &mut chunk[..size])?;
        if let Some(end) = chunk[..length].iter().position(|&b| b == 0) {
            path.extend_from_slice(&chunk[..end]);
            return Ok(OsString::from_vec(path));
        }
        path.extend_from_slice(&chunk[..length]);
    }
    Err(io::Error::other("unterminated syscall path"))
}

fn fd_path(pid: c::pid_t, fd: i32) -> io::Result<Option<PathBuf>> {
    let path = if fd == AT_CWD {
        format!("/proc/{pid}/cwd")
    } else {
        format!("/proc/{pid}/fd/{fd}")
    };
    match fs::read_link(path) {
        Ok(path) => Ok(path.is_absolute().then_some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn argument_path(pid: c::pid_t, dir: i32, address: u64) -> io::Result<Option<PathBuf>> {
    if address == 0 {
        return fd_path(pid, dir);
    }
    let path = PathBuf::from(cstring(pid, address)?);
    if path.is_absolute() {
        return Ok(Some(path));
    }
    Ok(fd_path(pid, dir)?.map(|base| {
        if path.as_os_str().is_empty() {
            base
        } else {
            base.join(path)
        }
    }))
}

fn open_access(flags: u64) -> PathAccess {
    if flags & c::O_PATH as u64 != 0 {
        Lookup
    } else if flags & ((c::O_ACCMODE | c::O_CREAT | c::O_TRUNC) as u64) != 0
        || flags & c::O_TMPFILE as u64 == c::O_TMPFILE as u64
    {
        Mutate
    } else if flags & c::O_DIRECTORY as u64 != 0 {
        Lookup
    } else {
        ReadContent
    }
}

fn address(pid: c::pid_t, trace: &mut Trace, ptr: u64, len: u64) -> io::Result<()> {
    if len < 2 || ptr == 0 {
        return Ok(());
    }
    let mut data = [0; 28];
    let size = (len as usize).min(data.len());
    let got = read_memory(pid, ptr, &mut data[..size])?;
    if got < 2 {
        return Err(io::Error::other("incomplete socket address"));
    }
    let family = i32::from(u16::from_ne_bytes([data[0], data[1]]));
    let loopback = match family {
        c::AF_INET if got >= 8 => Some(data[4] == 127),
        c::AF_INET6 if got >= 24 => {
            let ip = std::net::Ipv6Addr::from(<[u8; 16]>::try_from(&data[8..24]).unwrap());
            Some(ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback()))
        }
        _ => None,
    };
    trace.socket(family, loopback);
    Ok(())
}

fn decode(
    pid: c::pid_t,
    kind: Decode,
    arg: [u64; 6],
    startup: bool,
    loader: bool,
    trace: &mut Trace,
) -> io::Result<Option<Pending>> {
    let [a, b, d, e, f, g] = arg;
    let mut paths = Vec::new();
    let owned_memfds = &trace.owned_memfds;
    let is_open = matches!(kind, Open | OpenAt | OpenAt2);
    let mut add =
        |dir, ptr, access_kind, dev_null_write_ok, fd_for_memfd: Option<i32>| -> io::Result<()> {
            if let Some(path) = argument_path(pid, dir, ptr)? {
                let owned_memfd = fd_for_memfd.is_some_and(|fd| {
                    fd >= 0
                        && is_memfd_link(&path)
                        && fd_identity(pid, fd).is_some_and(|id| owned_memfds.contains(&id))
                });
                paths.push(Access {
                    pid,
                    path,
                    kind: access_kind,
                    loader,
                    is_open,
                    dev_null_write_ok,
                    owned_memfd,
                });
            }
            Ok(())
        };
    match kind {
        Open => add(AT_CWD, a, open_access(b), true, None)?,
        Creat => add(AT_CWD, a, Mutate, true, None)?,
        OpenAt => add(a as i32, b, open_access(d), true, None)?,
        OpenAt2 => {
            let mut flags = [0; 8];
            if read_memory(pid, d, &mut flags)? != flags.len() {
                return Err(io::Error::other("incomplete open_how"));
            }
            add(
                a as i32,
                b,
                open_access(u64::from_ne_bytes(flags)),
                true,
                None,
            )?;
        }
        Metadata => add(AT_CWD, a, Lookup, false, None)?,
        MetadataAt => add(a as i32, b, Lookup, false, None)?,
        MetadataFd if a > 2 => add(a as i32, 0, Lookup, false, Some(a as i32))?,
        Read => add(AT_CWD, a, ReadContent, false, None)?,
        ReadFd if a > 2 => add(a as i32, 0, ReadContent, false, Some(a as i32))?,
        MetadataFd | ReadFd => {}
        ListFd => {
            // Resolve the live descriptor so dup, inheritance and fd reuse
            // do not depend on which open call originally supplied it.
            add(a as i32, 0, ListDirectory, false, None)?;
            if paths.is_empty() {
                trace
                    .reason
                    .get_or_insert("could not resolve directory listing");
            }
        }
        Write => add(AT_CWD, a, Mutate, false, None)?,
        WriteAt => add(a as i32, b, Mutate, false, None)?,
        WriteFd => add(a as i32, 0, Mutate, false, Some(a as i32))?,
        Truncate => add(AT_CWD, a, Mutate, true, None)?,
        Ftruncate => add(a as i32, 0, Mutate, true, Some(a as i32))?,
        Rename | Link => {
            let source = if matches!(kind, Rename) {
                Mutate
            } else {
                ReadContent
            };
            add(AT_CWD, a, source, false, None)?;
            add(AT_CWD, b, Mutate, false, None)?;
        }
        RenameAt | LinkAt => {
            let source = if matches!(kind, RenameAt) {
                Mutate
            } else {
                ReadContent
            };
            add(a as i32, b, source, false, None)?;
            add(d as i32, e, Mutate, false, None)?;
        }
        Symlink => add(AT_CWD, b, Mutate, false, None)?,
        SymlinkAt => add(b as i32, d, Mutate, false, None)?,
        Socket => trace.socket(a as i32, None),
        Address => address(pid, trace, b, d)?,
        SendTo => address(pid, trace, f, g)?,
        Exec | ExecAt if !startup => {
            trace.exec = true;
            let path = if matches!(kind, Exec) {
                argument_path(pid, AT_CWD, a)?
            } else {
                argument_path(pid, a as i32, b)?
            };
            trace.executable(path.as_deref());
        }
        Exec | ExecAt | Process => {}
        MemfdCreate => return Ok(Some(Pending::MemfdCreate)),
        Other => {
            trace.reason.get_or_insert("unresolved file activity");
        }
    }
    Ok((!paths.is_empty()).then_some(Pending::Paths(paths)))
}

fn loader_text(pid: c::pid_t) -> Option<std::ops::Range<u64>> {
    let maps = fs::read_to_string(format!("/proc/{pid}/maps")).ok()?;
    let line = maps.lines().find(|line| {
        line.ends_with("/ld-linux-x86-64.so.2")
            && line
                .split_whitespace()
                .nth(1)
                .is_some_and(|mode| mode.contains('x'))
    })?;
    let (start, end) = line.split_whitespace().next()?.split_once('-')?;
    Some(u64::from_str_radix(start, 16).ok()?..u64::from_str_radix(end, 16).ok()?)
}

pub fn collect(root: c::pid_t, mut rules: Rules, filtered: bool, notify: impl FnOnce(i32, Value)) {
    rules.canonicalize();
    let mut trace = Trace::new();
    let mut notify = Some(notify);
    let mut pending: HashMap<c::pid_t, Pending> = HashMap::new();
    let mut exec_started = false;
    let mut loaders = HashMap::new();
    let mut descendants = BTreeSet::new();
    while let Ok((pid, status)) = process::wait(-1, c::__WALL) {
        if c::WIFEXITED(status) || c::WIFSIGNALED(status) {
            pending.remove(&pid);
            loaders.remove(&pid);
            descendants.remove(&pid);
            if c::WIFSIGNALED(status) && c::WTERMSIG(status) == c::SIGSYS {
                trace.denied = true;
                trace.reason.get_or_insert("sandbox syscall denied");
            }
            if pid == root
                && let Some(notify) = notify.take()
            {
                if !exec_started {
                    trace.reason.get_or_insert("sandboxed test did not start");
                }
                if !descendants.is_empty() {
                    trace
                        .reason
                        .get_or_insert("descendants still running after test exit");
                }
                let mut evidence = trace.evidence(filtered);
                if filtered {
                    evidence["denied"] = json!(trace.denied);
                    evidence["started"] = json!(exec_started);
                }
                notify(status, evidence);
                // EXITKILL reaps any tracees that outlived the test.
                return;
            }
            continue;
        }
        if !c::WIFSTOPPED(status) {
            continue;
        }
        let event = status >> 16;
        let signal = c::WSTOPSIG(status);
        let mut deliver = 0;
        match event {
            c::PTRACE_EVENT_SECCOMP => {
                let decoded = seccomp_stop(pid).and_then(|(index, ip, args)| {
                    let (_, kind) = *SYSCALLS
                        .get(index)
                        .ok_or_else(|| io::Error::other("unknown seccomp event"))?;
                    let in_loader = loaders
                        .get(&pid)
                        .is_some_and(|range: &std::ops::Range<u64>| range.contains(&ip));
                    if !in_loader {
                        loaders.remove(&pid);
                    }
                    if matches!(kind, ExecAt | Exec) && exec_started {
                        trace.executable(None);
                        trace.denied = true;
                        kill_tracee(pid);
                        return Ok(None);
                    }
                    decode(
                        pid,
                        kind,
                        args,
                        pid == root && !exec_started,
                        in_loader,
                        &mut trace,
                    )
                });
                match decoded {
                    Ok(Some(Pending::Paths(paths))) => {
                        let disallowed_mutate = paths.iter().any(|access| {
                            access.kind == Mutate
                                && !access.owned_memfd
                                && !resolve(&access.path).starts_with(&rules.temp)
                                && !(access.dev_null_write_ok
                                    && resolve(&access.path) == Path::new("/dev/null"))
                        });
                        if disallowed_mutate {
                            trace.denied = true;
                            trace.reason.get_or_insert("sandbox write outside TMPDIR");
                            kill_tracee(pid);
                        } else {
                            pending.insert(pid, Pending::Paths(paths));
                        }
                    }
                    Ok(Some(Pending::MemfdCreate)) => {
                        pending.insert(pid, Pending::MemfdCreate);
                    }
                    Ok(None) => {}
                    Err(_) => {
                        trace
                            .reason
                            .get_or_insert("could not read a syscall argument");
                    }
                }
            }
            c::PTRACE_EVENT_EXEC => {
                if let Some(range) = loader_text(pid) {
                    loaders.insert(pid, range);
                }
                if pid == root && !exec_started {
                    exec_started = true;
                } else {
                    trace.executable(fs::read_link(format!("/proc/{pid}/exe")).ok().as_deref());
                }
                if let Ok(old) = message(pid)
                    && old as c::pid_t != pid
                {
                    descendants.remove(&(old as c::pid_t));
                }
            }
            c::PTRACE_EVENT_CLONE | c::PTRACE_EVENT_FORK | c::PTRACE_EVENT_VFORK => {
                if let Ok(child) = message(pid) {
                    descendants.insert(child as c::pid_t);
                }
            }
            c::PTRACE_EVENT_STOP if signal != c::SIGTRAP => {
                let _ = ptrace(c::PTRACE_LISTEN, pid, std::ptr::null_mut());
                continue;
            }
            0 if signal == c::SIGTRAP | 0x80 => {
                if let Some(item) = pending.remove(&pid) {
                    if let Ok(regs) = registers(pid) {
                        let ret = regs.rax as i64;
                        match item {
                            Pending::Paths(paths) => {
                                for access in paths {
                                    trace.record_path(access, ret, &rules);
                                }
                            }
                            Pending::MemfdCreate => {
                                if ret >= 0
                                    && let Some(id) = fd_identity(pid, ret as i32)
                                {
                                    trace.owned_memfds.insert(id);
                                }
                            }
                        }
                    } else {
                        trace
                            .reason
                            .get_or_insert("could not read a syscall result");
                    }
                }
            }
            0 if signal == c::SIGSYS => {
                if let Ok(mut regs) = registers(pid)
                    && regs.orig_rax == c::SYS_socket as u64
                {
                    // RET_TRAP takes precedence over RET_TRACE. Return EACCES
                    // ourselves so a swallowed socket denial is still recorded.
                    trace.socket(regs.rdi as i32, None);
                    trace.denied = true;
                    regs.rax = (-i64::from(c::EACCES)) as u64;
                    if ptrace(
                        c::PTRACE_SETREGS,
                        pid,
                        (&mut regs as *mut c::user_regs_struct).cast(),
                    )
                    .is_err()
                    {
                        kill_tracee(pid);
                    }
                } else {
                    deliver = signal;
                }
            }
            0 => deliver = signal,
            _ => {}
        }
        let request = if pending.contains_key(&pid) {
            c::PTRACE_SYSCALL
        } else {
            c::PTRACE_CONT
        };
        let _ = ptrace(request, pid, deliver as usize as *mut _);
    }
}

fn kill_tracee(pid: c::pid_t) {
    // SAFETY: the positive PID is a live, stopped tracee.
    unsafe { c::kill(pid, c::SIGKILL) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_rules() -> Rules {
        Rules {
            checkout: "/fake-checkout".into(),
            temp: "/tmp".into(),
            binary: "/fake-checkout/bin".into(),
            libraries: vec![],
            sysfs_files: BTreeSet::from([PathBuf::from(
                "/sys/devices/pci0000:80/0000:80:01.3/numa_node",
            )]),
            sysfs_dirs: BTreeSet::new(),
            sysfs_lookups: BTreeSet::new(),
            absent_sysfs: BTreeSet::from([PathBuf::from("/sys/class/net/lo/device/numa_node")]),
        }
    }

    fn access(p: &str, kind: PathAccess) -> Access {
        Access {
            pid: 0,
            path: p.into(),
            kind,
            loader: false,
            is_open: false,
            dev_null_write_ok: false,
            owned_memfd: false,
        }
    }

    #[test]
    fn observer_allows_ancestor_dir_opens_but_rejects_listing_and_non_open_reads() {
        use std::os::fd::AsRawFd;
        let rules = test_rules();
        let pid = std::process::id() as c::pid_t;
        let root_fd = fs::File::open("/").unwrap();
        let etc_fd = fs::File::open("/etc").unwrap();
        let mut trace = Trace::new();
        for kind in [Lookup, ReadContent] {
            trace.record_path(
                Access {
                    pid,
                    is_open: true,
                    ..access("/", kind)
                },
                i64::from(root_fd.as_raw_fd()),
                &rules,
            );
        }
        assert_eq!(trace.evidence(true)["class"], "pure");

        // Swapped descriptor pointing to a non-ancestor dir is rejected even when entry path was "/".
        let mut swapped = Trace::new();
        swapped.record_path(
            Access {
                pid,
                is_open: true,
                ..access("/", ReadContent)
            },
            i64::from(etc_fd.as_raw_fd()),
            &rules,
        );
        assert_eq!(swapped.evidence(true)["class"], "other");

        // Listing an ancestor directory stays impure.
        let mut list = Trace::new();
        list.record_path(access("/", ListDirectory), 32, &rules);
        assert_eq!(list.evidence(true)["class"], "other");

        // Non-open ReadContent (e.g. statfs/getxattr) on an ancestor stays impure.
        let mut statfs = Trace::new();
        statfs.record_path(access("/", ReadContent), 0, &rules);
        assert_eq!(statfs.evidence(true)["class"], "other");

        // Opening a non-ancestor directory stays impure.
        let mut other = Trace::new();
        other.record_path(
            Access {
                pid,
                is_open: true,
                ..access("/etc", Lookup)
            },
            i64::from(etc_fd.as_raw_fd()),
            &rules,
        );
        assert_eq!(other.evidence(true)["class"], "other");
    }

    #[test]
    fn observer_records_paths_and_classifies_independently_of_log_budget() {
        let rules = test_rules();
        let mut trace = Trace::new();
        // Absent probes on non-allowlisted system paths are impure, not silently pure.
        trace.record_path(
            access("/etc/leto-missing", ReadContent),
            -i64::from(c::ENOENT),
            &rules,
        );
        assert_eq!(trace.evidence(true)["class"], "other");

        let mut trace = Trace::new();
        trace.record_path(access("/fake-checkout/fixture", ReadContent), 0, &rules);
        assert_eq!(trace.evidence(true)["class"], "files");
        trace.budget = 0;
        trace.record_path(access("/outside", Mutate), 0, &rules);
        assert_eq!(trace.evidence(true)["class"], "other");
        assert_eq!(trace.evidence(true)["truncated"], true);
        trace.executable(Some(Path::new("/usr/bin/true")));
        assert_eq!(trace.evidence(true)["class"], "exec");
        trace.socket(c::AF_INET, Some(true));
        assert_eq!(trace.evidence(true)["class"], "network");
    }

    #[test]
    fn observer_allows_static_sysfs_topology_and_rejects_volatile_sysfs() {
        let rules = test_rules();
        let mut trace = Trace::new();
        for (path, kind) in [
            ("/sys/devices/system/cpu", ReadContent),
            ("/sys/devices/system/cpu", ListDirectory),
            ("/sys/devices/system/cpu/online", ReadContent),
            ("/sys/devices/system/cpu/cpu0/topology/core_id", ReadContent),
            ("/sys/devices/system/cpu/cpu0/cache/index3/id", ReadContent),
            ("/sys/devices/system/node", ListDirectory),
            ("/sys/devices/system/node/online", ReadContent),
            ("/sys/devices/system/node/node0/cpulist", ReadContent),
            ("/sys/devices/system/node/node0/distance", ReadContent),
            ("/sys/devices/system/node/node0/meminfo", ReadContent),
            ("/sys/class/net", ReadContent),
            ("/sys/class/nvme", ListDirectory),
            (
                "/sys/devices/pci0000:80/0000:80:01.3/numa_node",
                ReadContent,
            ),
        ] {
            trace.record_path(access(path, kind), 0, &rules);
        }
        trace.record_path(
            access("/sys/class/net/lo/device/numa_node", ReadContent),
            -i64::from(c::ENOENT),
            &rules,
        );
        let ev = trace.evidence(true);
        assert_eq!(ev["class"], "pure", "{ev}");
        assert!(ev["reason"].is_null(), "{ev}");

        // Volatile sysfs paths and unkeyed device paths must stay impure.
        for bad in [
            "/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq",
            "/sys/devices/system/cpu/cpu0/cpuidle/state0/usage",
            "/sys/devices/system/node/node0/vmstat",
            "/sys/devices/pci0000:80/0000:80:01.3/statistics/rx_bytes",
            "/usr/share/terminfo/d/dumb",
        ] {
            let mut bad_trace = Trace::new();
            bad_trace.record_path(access(bad, ReadContent), 0, &rules);
            let ev = bad_trace.evidence(true);
            assert_eq!(ev["class"], "other", "{bad}: {ev}");
            assert!(
                ev["other_reads"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p.as_str() == Some(bad)),
                "disallowed sysfs path {bad} should appear in other_reads: {ev}"
            );
        }

        // Unkeyed absent numa_node probe is impure.
        let mut unkeyed_absent = Trace::new();
        unkeyed_absent.record_path(
            access("/sys/class/net/veth99/device/numa_node", ReadContent),
            -i64::from(c::ENOENT),
            &rules,
        );
        assert_eq!(unkeyed_absent.evidence(true)["class"], "other");
    }

    #[test]
    fn observer_allows_dev_null_open_truncate_and_owned_memfd_only() {
        let rules = test_rules();
        let mut trace = Trace::new();
        trace.record_path(
            Access {
                dev_null_write_ok: true,
                ..access("/dev/null", Mutate)
            },
            0,
            &rules,
        );
        trace.record_path(
            Access {
                owned_memfd: true,
                ..access("/memfd:test (deleted)", Mutate)
            },
            0,
            &rules,
        );
        assert_eq!(trace.evidence(true)["class"], "pure");

        // Non-open/truncate mutation (e.g. chmod/unlink) on /dev/null stays impure.
        let mut bad_null = Trace::new();
        bad_null.record_path(access("/dev/null", Mutate), 0, &rules);
        assert_eq!(bad_null.evidence(true)["class"], "other");

        // Unowned memfd stays impure.
        let mut bad_memfd = Trace::new();
        bad_memfd.record_path(access("/memfd:foreign (deleted)", ReadContent), 0, &rules);
        assert_eq!(bad_memfd.evidence(true)["class"], "other");
    }
}
