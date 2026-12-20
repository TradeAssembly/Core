use crate::policy::ValidatedPolicy;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub const MIN_LINUX_FS_KERNEL: &str = "5.13";
pub const MIN_LINUX_NET_KERNEL: &str = "5.13";

pub const LANDLOCK_ACCESS_FS_EXECUTE: u64 = 1 << 0;
pub const LANDLOCK_ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
pub const LANDLOCK_ACCESS_FS_READ_FILE: u64 = 1 << 2;
pub const LANDLOCK_ACCESS_FS_READ_DIR: u64 = 1 << 3;
pub const LANDLOCK_ACCESS_FS_REMOVE_DIR: u64 = 1 << 4;
pub const LANDLOCK_ACCESS_FS_REMOVE_FILE: u64 = 1 << 5;
pub const LANDLOCK_ACCESS_FS_MAKE_CHAR: u64 = 1 << 6;
pub const LANDLOCK_ACCESS_FS_MAKE_DIR: u64 = 1 << 7;
pub const LANDLOCK_ACCESS_FS_MAKE_REG: u64 = 1 << 8;
pub const LANDLOCK_ACCESS_FS_MAKE_SOCK: u64 = 1 << 9;
pub const LANDLOCK_ACCESS_FS_MAKE_FIFO: u64 = 1 << 10;
pub const LANDLOCK_ACCESS_FS_MAKE_BLOCK: u64 = 1 << 11;
pub const LANDLOCK_ACCESS_FS_MAKE_SYM: u64 = 1 << 12;
pub const LANDLOCK_ACCESS_FS_REFER: u64 = 1 << 13;
pub const LANDLOCK_ACCESS_FS_TRUNCATE: u64 = 1 << 14;

pub const LANDLOCK_ACCESS_NET_BIND_TCP: u64 = 1 << 0;
pub const LANDLOCK_ACCESS_NET_CONNECT_TCP: u64 = 1 << 1;
pub const LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;

const FILE_WRITE_BASE: u64 = LANDLOCK_ACCESS_FS_WRITE_FILE;
const DIR_WRITE_BASE: u64 = LANDLOCK_ACCESS_FS_WRITE_FILE
    | LANDLOCK_ACCESS_FS_REMOVE_DIR
    | LANDLOCK_ACCESS_FS_REMOVE_FILE
    | LANDLOCK_ACCESS_FS_MAKE_CHAR
    | LANDLOCK_ACCESS_FS_MAKE_DIR
    | LANDLOCK_ACCESS_FS_MAKE_REG
    | LANDLOCK_ACCESS_FS_MAKE_SOCK
    | LANDLOCK_ACCESS_FS_MAKE_FIFO
    | LANDLOCK_ACCESS_FS_MAKE_BLOCK
    | LANDLOCK_ACCESS_FS_MAKE_SYM;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FsAccessIntent {
    pub read: bool,
    pub write: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinuxSandboxPlan {
    pub handled_fs: u64,
    pub handled_net: u64,
    pub scoped: u64,
    pub needs_proxy: bool,
    pub allow_local_binding: bool,
    pub path_rules: BTreeMap<PathBuf, FsAccessIntent>,
}

pub fn handled_fs_mask_for_abi(abi: u32) -> u64 {
    let mut mask = LANDLOCK_ACCESS_FS_EXECUTE
        | LANDLOCK_ACCESS_FS_WRITE_FILE
        | LANDLOCK_ACCESS_FS_READ_FILE
        | LANDLOCK_ACCESS_FS_READ_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_FILE
        | LANDLOCK_ACCESS_FS_MAKE_CHAR
        | LANDLOCK_ACCESS_FS_MAKE_DIR
        | LANDLOCK_ACCESS_FS_MAKE_REG
        | LANDLOCK_ACCESS_FS_MAKE_SOCK
        | LANDLOCK_ACCESS_FS_MAKE_FIFO
        | LANDLOCK_ACCESS_FS_MAKE_BLOCK
        | LANDLOCK_ACCESS_FS_MAKE_SYM;
    if abi >= 2 {
        mask |= LANDLOCK_ACCESS_FS_REFER;
    }
    if abi >= 3 {
        mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
    }
    mask
}

/// On ABI >= 4 in offline mode, mark TCP connect/bind handled (with zero net rules)
/// so Landlock reinforces seccomp's offline network block. In proxy mode, network
/// isolation is enforced by an unprivileged `CLONE_NEWUSER | CLONE_NEWNET` namespace
/// with `lo` bridged via UDS, rather than `LANDLOCK_RULE_NET_PORT` (which lacks IP filtering).
pub fn handled_net_mask_for_abi(abi: u32, policy: &ValidatedPolicy) -> u64 {
    if !policy.needs_proxy() && abi >= 4 {
        return LANDLOCK_ACCESS_NET_CONNECT_TCP | LANDLOCK_ACCESS_NET_BIND_TCP;
    }
    0
}

pub fn handled_scope_for_abi(abi: u32) -> u64 {
    if abi >= 6 {
        LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET
    } else {
        0
    }
}

pub fn allowed_access_mask(intent: FsAccessIntent, is_dir: bool, abi: u32) -> u64 {
    let mut mask = 0u64;
    if intent.read {
        mask |= LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_READ_FILE;
        if is_dir {
            mask |= LANDLOCK_ACCESS_FS_READ_DIR;
        }
    }
    if intent.write {
        if is_dir {
            mask |= DIR_WRITE_BASE;
            if abi >= 2 {
                mask |= LANDLOCK_ACCESS_FS_REFER;
            }
            if abi >= 3 {
                mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
            }
        } else {
            mask |= FILE_WRITE_BASE;
            if abi >= 3 {
                mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
            }
        }
    }
    mask & handled_fs_mask_for_abi(abi)
}

/// Resolves symlinks and `.`/`..` segments to a canonical path even when the leaf
/// does not exist yet, returning `None` if no existing ancestor can be canonicalized.
fn resolve_policy_path(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(canon);
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    loop {
        if cur.as_os_str().is_empty() {
            return None;
        }
        if let Ok(canon) = std::fs::canonicalize(cur) {
            let mut full = canon;
            for seg in tail.into_iter().rev() {
                full.push(seg);
            }
            return Some(full);
        }
        let name = cur.file_name()?;
        if name == ".." || name == "." {
            return None;
        }
        tail.push(name.to_os_string());
        cur = cur.parent()?;
    }
}

fn clean_lexical_abs(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut stack: Vec<std::ffi::OsString> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                stack.pop();
            }
            Component::Normal(part) => stack.push(part.to_os_string()),
            Component::Prefix(_) => return None,
        }
    }
    let mut out = PathBuf::from("/");
    for part in stack {
        out.push(part);
    }
    Some(out)
}

fn resolve_canonical_rules(paths: &[PathBuf], skip_missing: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for raw in paths {
        if skip_missing {
            if let Ok(canon) = std::fs::canonicalize(raw) {
                out.push(canon);
            }
        } else if let Some(resolved) = resolve_policy_path(raw).or_else(|| clean_lexical_abs(raw)) {
            out.push(resolved);
        }
    }
    out
}

fn is_path_covered(candidate: &Path, rules: &[PathBuf]) -> Option<usize> {
    rules
        .iter()
        .filter(|rule| candidate.starts_with(rule))
        .map(|rule| rule.components().count())
        .max()
}

fn expand_allow_with_denies(
    allowed_raw: &[PathBuf],
    denied_raw: &[PathBuf],
    is_read: bool,
) -> Result<Vec<PathBuf>, String> {
    let allowed = resolve_canonical_rules(allowed_raw, true);
    let denied = resolve_canonical_rules(denied_raw, false);
    let mut resolved = Vec::new();

    for cand in &allowed {
        if let Some(deny_depth) = is_path_covered(cand, &denied) {
            let allow_depth = is_path_covered(cand, &allowed).unwrap_or(0);
            if deny_depth >= allow_depth {
                continue;
            }
        }
        // Any denied rule sitting strictly under `cand` must be excluded from `cand`
        // (strictly deeper allowed rules under `d` add themselves on their own loop pass).
        let nested_denies: Vec<PathBuf> = denied
            .iter()
            .filter(|d| d.starts_with(cand) && *d != cand)
            .cloned()
            .collect();
        if nested_denies.is_empty() {
            resolved.push(cand.clone());
            continue;
        }
        if !is_read {
            return Err(format!(
                "deny_write path '{}' nested inside allowed '{}' cannot be excluded safely on Landlock",
                nested_denies[0].display(),
                cand.display()
            ));
        }
        for d in &nested_denies {
            if !d.exists() && std::fs::symlink_metadata(d).is_err() {
                return Err(format!(
                    "deny_read path '{}' nested inside allowed '{}' cannot be excluded safely on Landlock",
                    d.display(),
                    cand.display()
                ));
            }
        }
        split_directory_excluding(cand, &nested_denies, &mut resolved)?;
    }
    Ok(resolved)
}

fn is_entry_excluded(path: &Path, excludes: &[PathBuf]) -> bool {
    if excludes.iter().any(|ex| path == ex || path.starts_with(ex)) {
        return true;
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        if excludes
            .iter()
            .any(|ex| canon == *ex || canon.starts_with(ex))
        {
            return true;
        }
    }
    false
}

fn split_directory_excluding(
    dir: &Path,
    excludes: &[PathBuf],
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    if is_entry_excluded(dir, excludes) {
        return Ok(());
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| {
        format!(
            "failed to inspect '{}' for Landlock rule: {e}",
            dir.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        out.push(dir.to_path_buf());
        return Ok(());
    }
    let relevant: Vec<&PathBuf> = excludes.iter().filter(|ex| ex.starts_with(dir)).collect();
    if relevant.is_empty() {
        out.push(dir.to_path_buf());
        return Ok(());
    }
    let entries = std::fs::read_dir(dir).map_err(|e| {
        format!(
            "failed to partition '{}' for Landlock rule: {e}",
            dir.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to iterate '{}': {e}", dir.display()))?;
        let child = entry.path();
        if is_entry_excluded(&child, excludes) {
            continue;
        }
        let child_meta = std::fs::symlink_metadata(&child)
            .map_err(|e| format!("failed to inspect '{}': {e}", child.display()))?;
        if child_meta.file_type().is_dir() && relevant.iter().any(|ex| ex.starts_with(&child)) {
            split_directory_excluding(&child, excludes, out)?;
        } else {
            out.push(child);
        }
    }
    Ok(())
}

pub fn build_linux_plan(
    policy: &ValidatedPolicy,
    executable: &Path,
    abi: u32,
) -> Result<LinuxSandboxPlan, String> {
    if abi < 1 {
        return Err(format!(
            "Linux filesystem sandboxing requires kernel >= {MIN_LINUX_FS_KERNEL} (Landlock ABI >= 1, found ABI {abi})"
        ));
    }
    let handled_net = handled_net_mask_for_abi(abi, policy);
    let scoped = handled_scope_for_abi(abi);

    // Note: `/proc/self` is intentionally omitted here because canonicalizing it in the parent
    // would expose `/proc/<parent_pid>` while denying the child's own `/proc/<child_pid>`.
    // Instead, `pre_exec` opens `/proc/self` post-`fork()` before `landlock_restrict_self`.
    let mut allow_read_paths: Vec<PathBuf> = [
        "/bin",
        "/sbin",
        "/usr",
        "/lib",
        "/lib64",
        "/lib32",
        "/etc/ssl",
        "/etc/ca-certificates",
        "/etc/pki",
        "/etc/ld.so.cache",
        "/etc/ld.so.conf",
        "/etc/ld.so.conf.d",
        "/etc/nsswitch.conf",
        "/etc/hosts",
        "/etc/resolv.conf",
        "/etc/localtime",
        "/dev/null",
        "/dev/urandom",
        "/dev/zero",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();

    for env_key in ["SSL_CERT_FILE", "SSL_CERT_DIR"] {
        if let Some(val) = std::env::var_os(env_key) {
            if !val.is_empty() {
                allow_read_paths.push(PathBuf::from(val));
            }
        }
    }

    allow_read_paths.push(executable.to_path_buf());
    if let Some(parent) = executable.parent() {
        allow_read_paths.push(parent.to_path_buf());
    }
    for raw in &policy.allow_read {
        allow_read_paths.push(PathBuf::from(raw));
    }

    let deny_read_paths: Vec<PathBuf> = policy.deny_read.iter().map(PathBuf::from).collect();
    let effective_read = expand_allow_with_denies(&allow_read_paths, &deny_read_paths, true)?;

    let mut allow_write_paths: Vec<PathBuf> = vec![PathBuf::from("/dev/null")];
    for raw in &policy.allow_write {
        allow_write_paths.push(PathBuf::from(raw));
    }
    for raw in &policy.allow_unix_sockets {
        allow_write_paths.push(PathBuf::from(raw));
    }
    let deny_write_paths: Vec<PathBuf> = policy.deny_write.iter().map(PathBuf::from).collect();
    let effective_write = expand_allow_with_denies(&allow_write_paths, &deny_write_paths, false)?;

    let mut path_rules: BTreeMap<PathBuf, FsAccessIntent> = BTreeMap::new();
    for path in effective_read {
        path_rules.entry(path).or_default().read = true;
    }
    for path in effective_write {
        path_rules.entry(path).or_default().write = true;
    }

    Ok(LinuxSandboxPlan {
        handled_fs: handled_fs_mask_for_abi(abi),
        handled_net,
        scoped,
        needs_proxy: policy.needs_proxy(),
        allow_local_binding: policy.allow_local_binding,
        path_rules,
    })
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LandlockRulesetAttr {
    pub handled_access_fs: u64,
    pub handled_access_net: u64,
    pub scoped: u64,
}

#[repr(C, packed)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LandlockPathBeneathAttr {
    pub allowed_access: u64,
    pub parent_fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BpfInsn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

const BPF_LD_W_ABS: u16 = 0x20;
const BPF_ALU_AND_K: u16 = 0x54;
const BPF_JMP_JEQ_K: u16 = 0x15;
const BPF_JMP_JGE_K: u16 = 0x35;
const BPF_RET_K: u16 = 0x06;

const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_RET_ERRNO_EPERM: u32 = 0x0005_0001; // SECCOMP_RET_ERRNO | EPERM(1)
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;

const X32_SYSCALL_BIT: u32 = 0x4000_0000;
const NR_IO_URING_SETUP: u32 = 425;
const NR_IO_URING_ENTER: u32 = 426;
const NR_IO_URING_REGISTER: u32 = 427;

const AF_UNIX: u32 = 1;
const AF_INET: u32 = 2;
const AF_INET6: u32 = 10;
const SOCK_STREAM: u32 = 1;
const SOCK_TYPE_MASK: u32 = 0xF;
const IPPROTO_TCP: u32 = 6;

pub const fn target_seccomp_arch_and_socket_nr() -> Option<(u32, u32)> {
    #[cfg(target_arch = "x86_64")]
    {
        Some((0xC000_003E, 41)) // AUDIT_ARCH_X86_64, __NR_socket
    }
    #[cfg(target_arch = "aarch64")]
    {
        Some((0xC000_00B7, 198)) // AUDIT_ARCH_AARCH64, __NR_socket
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        None
    }
}

/// Builds a strict seccomp-bpf filter:
/// - Kills any process invoking foreign arch or x32 ABI (`nr >= 0x4000_0000`).
/// - Rejects `io_uring_{setup,enter,register}` with `EPERM` so async ring I/O cannot bypass socket checks.
/// - Allowlists `socket()` domains strictly:
///   * Offline (`allow_proxy_tcp == false`): only `AF_UNIX` permitted; all other domains return `EPERM`.
///   * Proxied netns (`allow_proxy_tcp == true`): `AF_UNIX` and IPv4/IPv6 TCP streams (`SOCK_STREAM` with `protocol == 0 || IPPROTO_TCP`) only.
pub fn build_socket_seccomp_filter(
    audit_arch: u32,
    nr_socket: u32,
    allow_proxy_tcp: bool,
) -> Vec<BpfInsn> {
    let insn = |code: u16, jt: u8, jf: u8, k: u32| BpfInsn { code, jt, jf, k };
    let mut filter = vec![
        // [0] Check arch == audit_arch else KILL
        insn(BPF_LD_W_ABS, 0, 0, 4),
        // [1] if == audit_arch -> [3], else [2] KILL
        insn(BPF_JMP_JEQ_K, 1, 0, audit_arch),
        // [2]
        insn(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
        // [3] Check nr < X32_SYSCALL_BIT else KILL
        insn(BPF_LD_W_ABS, 0, 0, 0),
        // [4] if >= X32_SYSCALL_BIT -> [5] KILL, else [6]
        insn(BPF_JMP_JGE_K, 0, 1, X32_SYSCALL_BIT),
        // [5]
        insn(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
        // [6] Block io_uring_{setup,enter,register} -> [10] EPERM
        insn(BPF_JMP_JEQ_K, 3, 0, NR_IO_URING_SETUP),
        // [7]
        insn(BPF_JMP_JEQ_K, 2, 0, NR_IO_URING_ENTER),
        // [8]
        insn(BPF_JMP_JEQ_K, 1, 0, NR_IO_URING_REGISTER),
        // [9] if socket -> [11], else ALLOW ([10] wait: jump over EPERM!)
        insn(BPF_JMP_JEQ_K, 2, 1, nr_socket),
        // [10] EPERM
        insn(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EPERM),
        // [11] ALLOW
        insn(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
        // [12] Load socket domain (args[0])
        insn(BPF_LD_W_ABS, 0, 0, 16),
    ];

    if !allow_proxy_tcp {
        // Offline mode: AF_UNIX -> ALLOW ([14]), everything else -> EPERM ([15])
        // [13] if == AF_UNIX -> [14] ALLOW, else [15] EPERM
        filter.push(insn(BPF_JMP_JEQ_K, 0, 1, AF_UNIX));
        // [14]
        filter.push(insn(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW));
        // [15]
        filter.push(insn(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EPERM));
    } else {
        // Proxied netns mode:
        // [13] if == AF_UNIX -> [21] ALLOW
        // [14] if == AF_INET -> [16] check SOCK_STREAM
        // [15] if == AF_INET6 -> [16] check SOCK_STREAM, else -> [22] EPERM
        // [16] load args[1] (type)
        // [17] type &= 0xF
        // [18] if == SOCK_STREAM -> [19] check protocol, else -> [22] EPERM
        // [19] load args[2] (protocol)
        // [20] if == 0 -> [22] ALLOW? Wait: check offsets carefully:
        // Indices:
        //  13: JEQ AF_UNIX   jt=8 ([22] ALLOW), jf=0 ([14])
        //  14: JEQ AF_INET   jt=1 ([16] type),  jf=0 ([15])
        //  15: JEQ AF_INET6  jt=0 ([16] type),  jf=7 ([23] EPERM)
        //  16: LD args[1]
        //  17: AND 0xF
        //  18: JEQ SOCK_STREAM jt=0 ([19] proto), jf=4 ([23] EPERM)
        //  19: LD args[2]
        //  20: JEQ 0         jt=1 ([22] ALLOW), jf=0 ([21])
        //  21: JEQ IPPROTO_TCP jt=0 ([22] ALLOW), jf=1 ([23] EPERM)
        //  22: RET ALLOW
        //  23: RET EPERM
        filter.push(insn(BPF_JMP_JEQ_K, 8, 0, AF_UNIX));
        filter.push(insn(BPF_JMP_JEQ_K, 1, 0, AF_INET));
        filter.push(insn(BPF_JMP_JEQ_K, 0, 7, AF_INET6));
        filter.push(insn(BPF_LD_W_ABS, 0, 0, 24));
        filter.push(insn(BPF_ALU_AND_K, 0, 0, SOCK_TYPE_MASK));
        filter.push(insn(BPF_JMP_JEQ_K, 0, 4, SOCK_STREAM));
        filter.push(insn(BPF_LD_W_ABS, 0, 0, 32));
        filter.push(insn(BPF_JMP_JEQ_K, 1, 0, 0));
        filter.push(insn(BPF_JMP_JEQ_K, 0, 1, IPPROTO_TCP));
        filter.push(insn(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW));
        filter.push(insn(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EPERM));
    }

    filter
}

#[cfg(target_os = "linux")]
pub fn run_native_linux(
    invocation: &crate::ParsedInvocation,
    scrub: &dyn Fn(&mut std::process::Command) -> Result<(), ()>,
) -> Result<std::process::ExitCode, String> {
    use crate::proxy::AllowlistProxy;
    use std::io::{self, Write};
    use std::net::TcpStream;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    let policy = ValidatedPolicy::from_file(&invocation.settings)?;
    if !policy.needs_proxy() {
        return exec_landlocked_child(&policy, invocation, None, scrub);
    }

    // Proxied mode: start host AllowlistProxy on 127.0.0.1 and expose it into an isolated
    // CLONE_NEWUSER | CLONE_NEWNET child namespace over a private 0700/0600 Unix domain socket.
    let proxy = AllowlistProxy::start(policy)
        .map_err(|e| format!("failed to start host allowlist proxy: {e}"))?;
    let host_proxy_port = proxy.port();

    struct SocketDirGuard(PathBuf);
    impl Drop for SocketDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    static UDS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = UDS_SEQ.fetch_add(1, Ordering::Relaxed);
    let sock_dir = std::env::temp_dir().join(format!("ta-sbx-{}-{seq}", std::process::id()));
    let mut dir_builder = std::fs::DirBuilder::new();
    dir_builder.recursive(false).mode(0o700);
    dir_builder
        .create(&sock_dir)
        .map_err(|e| format!("failed to create sandbox proxy dir: {e}"))?;
    let _sock_guard = SocketDirGuard(sock_dir.clone());
    let uds_path = sock_dir.join("proxy.sock");

    let listener = UnixListener::bind(&uds_path)
        .map_err(|e| format!("failed to bind sandbox proxy socket: {e}"))?;
    std::fs::set_permissions(&uds_path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("failed to secure sandbox proxy socket: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("failed to configure sandbox proxy socket: {e}"))?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let loop_shutdown = Arc::clone(&shutdown);
    let relay_handle = thread::spawn(move || {
        while !loop_shutdown.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((uds_stream, _)) => {
                    thread::spawn(move || {
                        if let Ok(tcp) = TcpStream::connect(("127.0.0.1", host_proxy_port)) {
                            let _ = relay_uds_to_tcp(uds_stream, tcp);
                        }
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let self_exe = std::env::current_exe()
        .map_err(|e| format!("failed to resolve current sandbox launcher binary: {e}"))?;
    let mut helper_cmd = std::process::Command::new(self_exe);
    helper_cmd
        .arg("--linux-netns-helper")
        .arg(&uds_path)
        .arg("--settings")
        .arg(&invocation.settings)
        .arg(&invocation.executable)
        .args(&invocation.args);
    // Preserve sanitized helper env while ensuring child is scrubbed inside helper.
    let status_res = helper_cmd.status();

    shutdown.store(true, Ordering::Relaxed);
    if let Ok(mut poke) = std::os::unix::net::UnixStream::connect(&uds_path) {
        let _ = poke.flush();
    }
    let _ = relay_handle.join();
    drop(proxy);

    let status = status_res.map_err(|e| format!("failed to start netns sandbox helper: {e}"))?;
    Ok(status
        .code()
        .and_then(|c| u8::try_from(c).ok())
        .map(std::process::ExitCode::from)
        .unwrap_or(std::process::ExitCode::FAILURE))
}

#[cfg(target_os = "linux")]
fn relay_uds_to_tcp(
    uds: std::os::unix::net::UnixStream,
    tcp: std::net::TcpStream,
) -> std::io::Result<()> {
    let mut uds_read = uds.try_clone()?;
    let mut tcp_write = tcp.try_clone()?;
    let mut tcp_read = tcp;
    let mut uds_write = uds;
    let fwd = std::thread::spawn(move || {
        let _ = std::io::copy(&mut uds_read, &mut tcp_write);
        let _ = tcp_write.shutdown(std::net::Shutdown::Write);
    });
    let _ = std::io::copy(&mut tcp_read, &mut uds_write);
    let _ = uds_write.shutdown(std::net::Shutdown::Write);
    let _ = fwd.join();
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn run_netns_helper(
    args: &[std::ffi::OsString],
    scrub: &dyn Fn(&mut std::process::Command) -> Result<(), ()>,
) -> Result<std::process::ExitCode, String> {
    use std::ffi::OsStr;
    use std::net::TcpListener;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    if args.len() < 6 || args[3].as_os_str() != OsStr::new("--settings") {
        return Err("invalid --linux-netns-helper invocation".into());
    }
    let uds_path = PathBuf::from(&args[2]);
    let settings = PathBuf::from(&args[4]);
    let executable = PathBuf::from(&args[5]);
    if !executable.is_absolute() || !executable.is_file() {
        return Err("sandbox target executable must be an existing absolute file".into());
    }
    let invocation = crate::ParsedInvocation {
        settings,
        executable,
        args: args[6..].to_vec(),
    };
    let policy = ValidatedPolicy::from_file(&invocation.settings)?;

    // Ensure helper dies immediately if parent dies.
    unsafe {
        let _ = libc::prctl(
            libc::PR_SET_PDEATHSIG,
            libc::SIGKILL,
            0usize,
            0usize,
            0usize,
        );
    }

    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!(
            "Linux proxied network sandbox requires unprivileged user/network namespaces (unshare CLONE_NEWUSER|CLONE_NEWNET failed: {err}). On Ubuntu 24.04+ with AppArmor userns restrictions, configure an AppArmor profile permitting tradeassembly-sandbox."
        ));
    }
    write_proc_map(Path::new("/proc/self/setgroups"), "deny")?;
    write_proc_map(Path::new("/proc/self/uid_map"), &format!("{uid} {uid} 1\n"))?;
    write_proc_map(Path::new("/proc/self/gid_map"), &format!("{gid} {gid} 1\n"))?;
    bring_up_loopback()?;

    let ns_listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("failed to bind netns loopback relay: {e}"))?;
    let ns_port = ns_listener
        .local_addr()
        .map_err(|e| format!("failed to inspect netns loopback relay: {e}"))?
        .port();
    ns_listener
        .set_nonblocking(true)
        .map_err(|e| format!("failed to configure netns loopback relay: {e}"))?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let loop_shutdown = Arc::clone(&shutdown);
    let uds_target = uds_path.clone();
    let relay_handle = thread::spawn(move || {
        while !loop_shutdown.load(Ordering::Relaxed) {
            match ns_listener.accept() {
                Ok((tcp, _)) => {
                    let sock = uds_target.clone();
                    thread::spawn(move || {
                        if let Ok(uds) = UnixStream::connect(&sock) {
                            let _ = relay_uds_to_tcp(uds, tcp);
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let code = exec_landlocked_child(&policy, &invocation, Some(ns_port), scrub);
    shutdown.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(("127.0.0.1", ns_port));
    let _ = relay_handle.join();
    code
}

#[cfg(target_os = "linux")]
fn write_proc_map(path: &Path, contents: &str) -> Result<(), String> {
    std::fs::write(path, contents.as_bytes())
        .map_err(|e| format!("failed to write '{}': {e}", path.display()))
}

#[cfg(target_os = "linux")]
fn bring_up_loopback() -> Result<(), String> {
    const SIOCGIFFLAGS: libc::c_ulong = 0x8913;
    const SIOCSIFFLAGS: libc::c_ulong = 0x8914;
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        return Err(format!(
            "failed to open ioctl socket for lo: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut ifr: libc::ifreq = unsafe { std::mem::zeroed() };
    ifr.ifr_name[0] = b'l' as libc::c_char;
    ifr.ifr_name[1] = b'o' as libc::c_char;
    let rc_get = unsafe { libc::ioctl(fd, SIOCGIFFLAGS as _, &mut ifr) };
    if rc_get != 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(format!("SIOCGIFFLAGS(lo) failed: {err}"));
    }
    unsafe {
        ifr.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
    }
    let rc_set = unsafe { libc::ioctl(fd, SIOCSIFFLAGS as _, &ifr) };
    let err = std::io::Error::last_os_error();
    unsafe { libc::close(fd) };
    if rc_set != 0 {
        return Err(format!("SIOCSIFFLAGS(lo) failed: {err}"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn exec_landlocked_child(
    policy: &ValidatedPolicy,
    invocation: &crate::ParsedInvocation,
    proxy_port: Option<u16>,
    scrub: &dyn Fn(&mut std::process::Command) -> Result<(), ()>,
) -> Result<std::process::ExitCode, String> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;
    use std::process::ExitCode;

    const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
    const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
    const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;
    const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;
    const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

    #[repr(C)]
    struct SockFprog {
        len: u16,
        filter: *const BpfInsn,
    }

    let abi_raw = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            std::ptr::null::<libc::c_void>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if abi_raw <= 0 {
        return Err(format!(
            "Linux Landlock LSM unavailable or disabled (requires kernel >= {MIN_LINUX_FS_KERNEL})"
        ));
    }
    let abi = abi_raw as u32;
    let plan = build_linux_plan(policy, &invocation.executable, abi)?;

    let (audit_arch, nr_socket) = target_seccomp_arch_and_socket_nr()
        .ok_or_else(|| "unsupported Linux architecture for seccomp sandbox".to_string())?;
    let bpf_insns = build_socket_seccomp_filter(audit_arch, nr_socket, proxy_port.is_some());

    let attr = LandlockRulesetAttr {
        handled_access_fs: plan.handled_fs,
        handled_access_net: plan.handled_net,
        scoped: plan.scoped,
    };
    let attr_size = if abi >= 6 {
        3 * std::mem::size_of::<u64>()
    } else if abi >= 4 {
        2 * std::mem::size_of::<u64>()
    } else {
        std::mem::size_of::<u64>()
    };
    let ruleset_raw = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            &attr as *const LandlockRulesetAttr,
            attr_size,
            0u32,
        )
    };
    if ruleset_raw < 0 {
        return Err(format!(
            "landlock_create_ruleset failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let ruleset_fd = unsafe { OwnedFd::from_raw_fd(ruleset_raw as i32) };

    for (path, intent) in &plan.path_rules {
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| format!("invalid NUL byte in path '{}'", path.display()))?;
        let raw_fd = unsafe { libc::open(cpath.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if raw_fd < 0 {
            return Err(format!(
                "failed to open Landlock target '{}': {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let target_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(target_fd.as_raw_fd(), &mut st) } != 0 {
            return Err(format!(
                "fstat failed for Landlock target '{}': {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let access = allowed_access_mask(*intent, is_dir, abi);
        if access == 0 {
            continue;
        }
        let path_attr = LandlockPathBeneathAttr {
            allowed_access: access,
            parent_fd: target_fd.as_raw_fd(),
        };
        let added = unsafe {
            libc::syscall(
                SYS_LANDLOCK_ADD_RULE,
                ruleset_fd.as_raw_fd(),
                LANDLOCK_RULE_PATH_BENEATH,
                &path_attr as *const LandlockPathBeneathAttr,
                0u32,
            )
        };
        if added < 0 {
            return Err(format!(
                "landlock_add_rule failed for '{}': {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
    }

    let mut command = std::process::Command::new(&invocation.executable);
    command.args(&invocation.args);
    scrub(&mut command).map_err(|_| "environment scrub failed".to_string())?;
    if let Some(port) = proxy_port {
        let proxy_url = format!("http://127.0.0.1:{port}");
        command.env("HTTP_PROXY", &proxy_url);
        command.env("HTTPS_PROXY", &proxy_url);
        command.env("http_proxy", &proxy_url);
        command.env("https_proxy", &proxy_url);
        command.env("ALL_PROXY", &proxy_url);
        command.env("NO_PROXY", "");
        command.env("no_proxy", "");
    }

    let raw_ruleset = ruleset_fd.as_raw_fd();
    let self_access = allowed_access_mask(
        FsAccessIntent {
            read: true,
            write: false,
        },
        true,
        abi,
    );
    let bpf_len = u16::try_from(bpf_insns.len())
        .map_err(|_| "seccomp filter program exceeds maximum length".to_string())?;

    unsafe {
        command.pre_exec(move || {
            // Post-fork(): grant Landlock access to the child's own /proc/self without
            // opening the parent launcher's /proc/<parent_pid>.
            let self_fd = libc::open(c"/proc/self".as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
            if self_fd >= 0 {
                let path_attr = LandlockPathBeneathAttr {
                    allowed_access: self_access,
                    parent_fd: self_fd,
                };
                let rc = libc::syscall(
                    SYS_LANDLOCK_ADD_RULE,
                    raw_ruleset,
                    LANDLOCK_RULE_PATH_BENEATH,
                    &path_attr as *const LandlockPathBeneathAttr,
                    0u32,
                );
                libc::close(self_fd);
                if rc < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }

            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1usize, 0usize, 0usize, 0usize) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, raw_ruleset, 0u32) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::close(raw_ruleset);
            let prog = SockFprog {
                len: bpf_len,
                filter: bpf_insns.as_ptr(),
            };
            if libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &prog as *const SockFprog,
                0usize,
                0usize,
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let status = command
        .status()
        .map_err(|e| format!("failed to start sandboxed Linux process: {e}"))?;
    drop(ruleset_fd);
    Ok(status
        .code()
        .and_then(|c| u8::try_from(c).ok())
        .map(ExitCode::from)
        .unwrap_or(ExitCode::FAILURE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{FilesystemPolicy, NetworkPolicy, SandboxSettings, ValidatedPolicy};
    use tempfile::tempdir;

    fn sample_policy(
        domains: Vec<&str>,
        deny_read: Vec<&str>,
        allow_read: Vec<&str>,
        allow_write: Vec<&str>,
        deny_write: Vec<&str>,
    ) -> ValidatedPolicy {
        let settings = SandboxSettings {
            network: NetworkPolicy {
                allowed_domains: domains.into_iter().map(str::to_string).collect(),
                denied_domains: Vec::new(),
                allow_local_binding: false,
                allow_unix_sockets: Vec::new(),
            },
            filesystem: FilesystemPolicy {
                deny_read: deny_read.into_iter().map(str::to_string).collect(),
                allow_read: allow_read.into_iter().map(str::to_string).collect(),
                allow_write: allow_write.into_iter().map(str::to_string).collect(),
                deny_write: deny_write.into_iter().map(str::to_string).collect(),
            },
            allow_apple_events: false,
        };
        ValidatedPolicy::from_settings(settings).expect("valid policy")
    }

    #[derive(Clone, Copy)]
    struct TestSeccompData {
        nr: u32,
        arch: u32,
        args: [u32; 6],
    }

    fn eval_bpf(insns: &[BpfInsn], data: TestSeccompData) -> u32 {
        let mut pc = 0usize;
        let mut a = 0u32;
        loop {
            let i = insns[pc];
            match i.code {
                BPF_LD_W_ABS => {
                    a = match i.k {
                        0 => data.nr,
                        4 => data.arch,
                        16 => data.args[0],
                        24 => data.args[1],
                        32 => data.args[2],
                        _ => 0,
                    };
                    pc += 1;
                }
                BPF_ALU_AND_K => {
                    a &= i.k;
                    pc += 1;
                }
                BPF_JMP_JEQ_K => {
                    let branch = if a == i.k { i.jt } else { i.jf } as usize;
                    pc += 1 + branch;
                }
                BPF_JMP_JGE_K => {
                    let branch = if a >= i.k { i.jt } else { i.jf } as usize;
                    pc += 1 + branch;
                }
                BPF_RET_K => return i.k,
                other => panic!("unexpected opcode {other}"),
            }
        }
    }

    #[test]
    fn uapi_struct_sizes_match_linux_kernel_abi() {
        assert_eq!(std::mem::size_of::<LandlockPathBeneathAttr>(), 12);
        assert_eq!(std::mem::size_of::<LandlockRulesetAttr>(), 24);
    }

    #[test]
    fn seccomp_filter_blocks_x32_io_uring_non_tcp_and_foreign_families() {
        let arch = 0xC000_003E;
        let nr_socket = 41;
        let offline = build_socket_seccomp_filter(arch, nr_socket, false);
        let proxied = build_socket_seccomp_filter(arch, nr_socket, true);

        for f in [&offline, &proxied] {
            // Foreign arch killed
            assert_eq!(
                eval_bpf(
                    f,
                    TestSeccompData {
                        nr: nr_socket,
                        arch: 0x1234,
                        args: [AF_UNIX, SOCK_STREAM, 0, 0, 0, 0],
                    }
                ),
                SECCOMP_RET_KILL_PROCESS
            );
            // x32 ABI bit killed
            assert_eq!(
                eval_bpf(
                    f,
                    TestSeccompData {
                        nr: X32_SYSCALL_BIT | nr_socket,
                        arch,
                        args: [AF_INET, SOCK_STREAM, 0, 0, 0, 0],
                    }
                ),
                SECCOMP_RET_KILL_PROCESS
            );
            // io_uring denied
            for nr in [NR_IO_URING_SETUP, NR_IO_URING_ENTER, NR_IO_URING_REGISTER] {
                assert_eq!(
                    eval_bpf(
                        f,
                        TestSeccompData {
                            nr,
                            arch,
                            args: [0; 6],
                        }
                    ),
                    SECCOMP_RET_ERRNO_EPERM
                );
            }
            // AF_UNIX allowed
            assert_eq!(
                eval_bpf(
                    f,
                    TestSeccompData {
                        nr: nr_socket,
                        arch,
                        args: [AF_UNIX, SOCK_STREAM, 0, 0, 0, 0],
                    }
                ),
                SECCOMP_RET_ALLOW
            );
            // AF_PACKET / AF_NETLINK rejected
            assert_eq!(
                eval_bpf(
                    f,
                    TestSeccompData {
                        nr: nr_socket,
                        arch,
                        args: [17, 3, 0, 0, 0, 0],
                    }
                ),
                SECCOMP_RET_ERRNO_EPERM
            );
        }

        // Offline blocks AF_INET + AF_INET6 TCP
        assert_eq!(
            eval_bpf(
                &offline,
                TestSeccompData {
                    nr: nr_socket,
                    arch,
                    args: [AF_INET, SOCK_STREAM, 0, 0, 0, 0],
                }
            ),
            SECCOMP_RET_ERRNO_EPERM
        );

        // Proxied allows IPv4/IPv6 TCP streams (proto 0 or 6), rejects UDP and SCTP
        assert_eq!(
            eval_bpf(
                &proxied,
                TestSeccompData {
                    nr: nr_socket,
                    arch,
                    args: [AF_INET, SOCK_STREAM | 0o2000000, IPPROTO_TCP, 0, 0, 0],
                }
            ),
            SECCOMP_RET_ALLOW
        );
        assert_eq!(
            eval_bpf(
                &proxied,
                TestSeccompData {
                    nr: nr_socket,
                    arch,
                    args: [AF_INET6, SOCK_STREAM, 0, 0, 0, 0],
                }
            ),
            SECCOMP_RET_ALLOW
        );
        assert_eq!(
            eval_bpf(
                &proxied,
                TestSeccompData {
                    nr: nr_socket,
                    arch,
                    args: [AF_INET, 2 /* SOCK_DGRAM */, 0, 0, 0, 0],
                }
            ),
            SECCOMP_RET_ERRNO_EPERM
        );
        assert_eq!(
            eval_bpf(
                &proxied,
                TestSeccompData {
                    nr: nr_socket,
                    arch,
                    args: [AF_INET, SOCK_STREAM, 132 /* IPPROTO_SCTP */, 0, 0, 0],
                }
            ),
            SECCOMP_RET_ERRNO_EPERM
        );
    }

    #[test]
    fn canonical_path_rules_defeat_symlinks_equal_ties_and_nested_deny_write() {
        let dir = tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let real_home = root.join("home");
        let allowed_plugin = real_home.join("plugins/alpaca");
        let denied_secret = real_home.join("secret");
        let sibling = real_home.join("public");
        std::fs::create_dir_all(&allowed_plugin).unwrap();
        std::fs::create_dir_all(&denied_secret).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();

        #[cfg(unix)]
        let symlink_to_secret = sibling.join("leak");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&denied_secret, &symlink_to_secret).unwrap();

        let exe = allowed_plugin.join("plugin-bin");
        std::fs::write(&exe, b"bin").unwrap();

        let policy = sample_policy(
            vec![],
            vec![denied_secret.to_str().unwrap()],
            vec![
                real_home.to_str().unwrap(),
                allowed_plugin.to_str().unwrap(),
                denied_secret.to_str().unwrap(), // equal-depth tie: deny must win!
            ],
            vec![],
            vec![],
        );
        let plan = build_linux_plan(&policy, &exe, 4).expect("plan");
        assert!(!plan.path_rules.contains_key(Path::new("/proc/self")));
        assert!(!plan.path_rules.contains_key(&denied_secret));
        #[cfg(unix)]
        assert!(!plan.path_rules.contains_key(&symlink_to_secret));
        assert!(plan.path_rules.contains_key(&sibling));
        assert!(plan.path_rules.contains_key(&allowed_plugin));

        // Nested deny_write inside allow_write fails closed.
        let nested_write_err = sample_policy(
            vec![],
            vec![],
            vec![],
            vec![sibling.to_str().unwrap()],
            vec![sibling.join("readonly").to_str().unwrap()],
        );
        assert!(build_linux_plan(&nested_write_err, &exe, 4).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn real_linux_sandbox_enforces_stdio_proc_self_symlinks_and_netns_proxy() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};

        let dir = tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let work = root.join("work");
        let secret_dir = root.join("secret");
        let secret_file = secret_dir.join("key.txt");
        let link_to_secret = work.join("link_secret");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&secret_dir).unwrap();
        std::fs::write(&secret_file, b"TOP_SECRET").unwrap();
        std::os::unix::fs::symlink(&secret_dir, &link_to_secret).unwrap();

        let py = PathBuf::from("/usr/bin/python3");
        if !py.is_file() {
            return;
        }

        // 1. Offline mode: stdin/stdout works, /proc/self/exe works, parent /proc/<ppid> and symlink deny_read fail, raw TCP fails.
        let host_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host_port = host_listener.local_addr().unwrap().port();
        let settings_offline = dir.path().join("offline.json");
        std::fs::write(
            &settings_offline,
            serde_json::json!({
                "network": { "allowedDomains": [], "deniedDomains": [], "allowLocalBinding": false, "allowUnixSockets": [] },
                "filesystem": {
                    "denyRead": [secret_dir.to_str().unwrap()],
                    "allowRead": [work.to_str().unwrap()],
                    "allowWrite": [],
                    "denyWrite": []
                }
            })
            .to_string(),
        )
        .unwrap();

        let script_offline = work.join("check_offline.py");
        std::fs::write(
            &script_offline,
            format!(
                r#"import os, socket, sys
assert sys.stdin.read().strip() == "hello-pipe"
assert os.path.realpath("/proc/self/exe")
ppid = {ppid}
for blocked in [{secret:?}, {link:?}, f"/proc/{{ppid}}/cmdline"]:
    try:
        open(blocked, "rb").read()
        raise AssertionError(f"unexpected read access to {{blocked}}")
    except OSError:
        pass
try:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(1.0)
    s.connect(("127.0.0.1", {host_port}))
    raise AssertionError("unexpected AF_INET connect succeeded offline")
except OSError:
    pass
sys.stdout.write("offline-ok\n")
"#,
                ppid = std::process::id(),
                secret = secret_file.to_str().unwrap(),
                link = link_to_secret.to_str().unwrap(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script_offline, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Spawn helper using `run_native_linux` via a subprocess calling `cargo`/binary? Better: execute `Command::new(&py)` directly via `exec_landlocked_child`? Notice piped stdin/stdout works via Command inside `tests`! Wait: `exec_landlocked_child` uses `command.status()` which inherits stdio from the test runner — so if we test piped stdio cleanly, run Python script reading a pre-created pipe fd or spawn the compiled binary `tradeassembly-sandbox` (`CARGO_BIN_EXE_tradeassembly-sandbox`).
        let bin_path = PathBuf::from(env!("CARGO_BIN_EXE_tradeassembly-sandbox"));
        let mut child = Command::new(&bin_path)
            .arg("--settings")
            .arg(&settings_offline)
            .arg(&py)
            .arg(&script_offline)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn offline sandbox");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"hello-pipe\n")
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "offline sandbox test failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "offline-ok");

        // 2. Proxied mode: direct TCP to host_port MUST fail (isolated CLONE_NEWNET has no host route!),
        //    while HTTP_PROXY connects through AllowlistProxy only to allowlisted domain (and rejects others).
        let proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_port = proxy_listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = proxy_listener.accept() {
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\npong");
            }
        });

        let settings_proxy = dir.path().join("proxy.json");
        std::fs::write(
            &settings_proxy,
            serde_json::json!({
                "network": { "allowedDomains": ["localhost"], "deniedDomains": [], "allowLocalBinding": true, "allowUnixSockets": [] },
                "filesystem": { "denyRead": [], "allowRead": [work.to_str().unwrap()], "allowWrite": [], "denyWrite": [] }
            })
            .to_string(),
        )
        .unwrap();

        let script_proxy = work.join("check_proxy.py");
        std::fs::write(
            &script_proxy,
            format!(
                r#"import os, socket, sys, urllib.request, urllib.error
# Direct connect to host port outside proxy must fail inside isolated netns
try:
    s = socket.create_connection(("127.0.0.1", {host_port}), timeout=1.0)
    raise AssertionError("direct TCP escaped isolated netns!")
except OSError:
    pass
# Disallowed domain via proxy must fail
try:
    urllib.request.urlopen("http://example.com/", timeout=2.0)
    raise AssertionError("disallowed domain succeeded through proxy!")
except Exception:
    pass
# Allowlisted localhost through proxy must succeed
body = urllib.request.urlopen("http://localhost:{target_port}/", timeout=3.0).read().decode()
assert body == "pong", f"unexpected body: {{body!r}}"
sys.stdout.write("proxy-ok\n")
"#,
            ),
        )
        .unwrap();
        let proxy_out = Command::new(&bin_path)
            .arg("--settings")
            .arg(&settings_proxy)
            .arg(&py)
            .arg(&script_proxy)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("spawn proxied sandbox");
        assert!(
            proxy_out.status.success(),
            "proxied sandbox test failed: stderr={}",
            String::from_utf8_lossy(&proxy_out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&proxy_out.stdout).trim(),
            "proxy-ok"
        );
    }
}
