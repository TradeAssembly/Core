use crate::policy::ValidatedPolicy;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const MIN_LINUX_FS_KERNEL: &str = "5.13";
pub const MIN_LINUX_NET_KERNEL: &str = "6.7";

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
    pub needs_proxy: bool,
    pub proxy_port: Option<u16>,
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

pub fn handled_net_mask_for_abi(abi: u32, policy: &ValidatedPolicy) -> Result<u64, String> {
    if !policy.needs_proxy() {
        return Ok(0);
    }
    if abi < 4 {
        return Err(format!(
            "Linux outbound domain allowlisting requires kernel >= {MIN_LINUX_NET_KERNEL} (Landlock ABI >= 4, found ABI {abi})"
        ));
    }
    let mut mask = LANDLOCK_ACCESS_NET_CONNECT_TCP;
    if !policy.allow_local_binding {
        mask |= LANDLOCK_ACCESS_NET_BIND_TCP;
    }
    Ok(mask)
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

fn normalized_candidates(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    if let Ok(canon) = std::fs::canonicalize(path) {
        if canon != path {
            out.push(canon);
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
    allowed: &[PathBuf],
    denied: &[PathBuf],
    is_read: bool,
) -> Result<Vec<PathBuf>, String> {
    let mut resolved = Vec::new();
    for root in allowed {
        for cand in normalized_candidates(root) {
            if !cand.exists() {
                continue;
            }
            if let Some(deny_depth) = is_path_covered(&cand, denied) {
                let allow_depth = is_path_covered(&cand, allowed).unwrap_or(0);
                if deny_depth >= allow_depth {
                    continue;
                }
            }
            // Check whether any deny rule sits strictly *under* this allowed directory without a deeper allow override.
            let nested_denies: Vec<PathBuf> = denied
                .iter()
                .filter(|d| d.starts_with(&cand) && *d != &cand)
                .filter(|d| is_path_covered(d, allowed).unwrap_or(0) <= cand.components().count())
                .cloned()
                .collect();
            if nested_denies.is_empty() {
                resolved.push(cand);
                continue;
            }
            // Landlock cannot subtract a child from a parent rule directly.
            // Subtract only when all nested denies currently exist as distinct paths under `cand`,
            // otherwise fail closed so an uncreated restricted path cannot be opened later.
            for d in &nested_denies {
                if !d.exists() && std::fs::symlink_metadata(d).is_err() {
                    let kind = if is_read { "deny_read" } else { "deny_write" };
                    return Err(format!(
                        "{kind} path '{}' nested inside allowed '{}' cannot be excluded safely on Landlock",
                        d.display(),
                        cand.display()
                    ));
                }
            }
            split_directory_excluding(&cand, &nested_denies, &mut resolved)?;
        }
    }
    Ok(resolved)
}

fn split_directory_excluding(
    dir: &Path,
    excludes: &[PathBuf],
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    if excludes.iter().any(|ex| ex == dir) {
        return Ok(());
    }
    if !dir.is_dir() {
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
        if relevant.contains(&&child) {
            continue;
        }
        if relevant.iter().any(|ex| ex.starts_with(&child)) {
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
    proxy_port: Option<u16>,
) -> Result<LinuxSandboxPlan, String> {
    if abi < 1 {
        return Err(format!(
            "Linux filesystem sandboxing requires kernel >= {MIN_LINUX_FS_KERNEL} (Landlock ABI >= 1, found ABI {abi})"
        ));
    }
    let handled_net = handled_net_mask_for_abi(abi, policy)?;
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
        "/proc/self",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();

    allow_read_paths.push(executable.to_path_buf());
    if let Some(parent) = executable.parent() {
        allow_read_paths.push(parent.to_path_buf());
    }
    for raw in &policy.allow_read {
        allow_read_paths.push(PathBuf::from(raw));
    }

    let deny_read_paths: Vec<PathBuf> = policy
        .deny_read
        .iter()
        .flat_map(|r| normalized_candidates(Path::new(r)))
        .collect();
    let effective_read = expand_allow_with_denies(&allow_read_paths, &deny_read_paths, true)?;

    let mut allow_write_paths: Vec<PathBuf> = vec![PathBuf::from("/dev/null")];
    for raw in &policy.allow_write {
        allow_write_paths.push(PathBuf::from(raw));
    }
    for raw in &policy.allow_unix_sockets {
        allow_write_paths.push(PathBuf::from(raw));
    }
    let deny_write_paths: Vec<PathBuf> = policy
        .deny_write
        .iter()
        .flat_map(|r| normalized_candidates(Path::new(r)))
        .collect();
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
        needs_proxy: policy.needs_proxy(),
        proxy_port,
        allow_local_binding: policy.allow_local_binding,
        path_rules,
    })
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
const BPF_RET_K: u16 = 0x06;

const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_RET_ERRNO_EPERM: u32 = 0x0005_0001; // SECCOMP_RET_ERRNO | EPERM(1)
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;

const AF_INET: u32 = 2;
const AF_INET6: u32 = 10;
const AF_PACKET: u32 = 17;
const SOCK_STREAM: u32 = 1;
const SOCK_TYPE_MASK: u32 = 0xF;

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

pub fn build_socket_seccomp_filter(
    audit_arch: u32,
    nr_socket: u32,
    allow_proxy_tcp: bool,
) -> Vec<BpfInsn> {
    let insn = |code: u16, jt: u8, jf: u8, k: u32| BpfInsn { code, jt, jf, k };
    if !allow_proxy_tcp {
        // Reject AF_INET, AF_INET6, and AF_PACKET sockets entirely.
        vec![
            insn(BPF_LD_W_ABS, 0, 0, 4), // seccomp_data.arch
            insn(BPF_JMP_JEQ_K, 1, 0, audit_arch),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
            insn(BPF_LD_W_ABS, 0, 0, 0), // seccomp_data.nr
            insn(BPF_JMP_JEQ_K, 1, 0, nr_socket),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
            insn(BPF_LD_W_ABS, 0, 0, 16), // args[0] = domain
            insn(BPF_JMP_JEQ_K, 2, 0, AF_INET),
            insn(BPF_JMP_JEQ_K, 1, 0, AF_INET6),
            insn(BPF_JMP_JEQ_K, 0, 1, AF_PACKET),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EPERM),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
        ]
    } else {
        // Proxy mode (paired with Landlock ABI >= 4 connect port restriction):
        // Block AF_PACKET completely, and block non-SOCK_STREAM (e.g. UDP/raw) on AF_INET/AF_INET6.
        vec![
            insn(BPF_LD_W_ABS, 0, 0, 4),
            insn(BPF_JMP_JEQ_K, 1, 0, audit_arch),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
            insn(BPF_LD_W_ABS, 0, 0, 0),
            insn(BPF_JMP_JEQ_K, 1, 0, nr_socket),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
            insn(BPF_LD_W_ABS, 0, 0, 16), // args[0] = domain
            insn(BPF_JMP_JEQ_K, 3, 0, AF_PACKET),
            insn(BPF_JMP_JEQ_K, 3, 0, AF_INET),
            insn(BPF_JMP_JEQ_K, 2, 0, AF_INET6),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EPERM),
            insn(BPF_LD_W_ABS, 0, 0, 24), // args[1] = type
            insn(BPF_ALU_AND_K, 0, 0, SOCK_TYPE_MASK),
            insn(BPF_JMP_JEQ_K, 1, 0, SOCK_STREAM),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EPERM),
            insn(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
        ]
    }
}

#[cfg(target_os = "linux")]
pub fn run_native_linux(
    invocation: &crate::ParsedInvocation,
    scrub: &dyn Fn(&mut std::process::Command) -> Result<(), ()>,
) -> Result<std::process::ExitCode, String> {
    use crate::proxy::AllowlistProxy;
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
    const LANDLOCK_RULE_NET_PORT: u32 = 2;

    #[repr(C)]
    struct LandlockRulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
    }

    #[repr(C)]
    struct LandlockPathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    #[repr(C)]
    struct LandlockNetPortAttr {
        allowed_access: u64,
        port: u64,
    }

    #[repr(C)]
    struct SockFprog {
        len: u16,
        filter: *const BpfInsn,
    }

    let policy = ValidatedPolicy::from_file(&invocation.settings)?;
    let proxy = if policy.needs_proxy() {
        Some(
            AllowlistProxy::start(policy.clone())
                .map_err(|_| "proxy startup failed".to_string())?,
        )
    } else {
        None
    };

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
    let plan = build_linux_plan(
        &policy,
        &invocation.executable,
        abi,
        proxy.as_ref().map(AllowlistProxy::port),
    )?;

    let (audit_arch, nr_socket) = target_seccomp_arch_and_socket_nr()
        .ok_or_else(|| "unsupported Linux architecture for seccomp sandbox".to_string())?;
    let bpf_insns = build_socket_seccomp_filter(audit_arch, nr_socket, plan.needs_proxy);

    let attr = LandlockRulesetAttr {
        handled_access_fs: plan.handled_fs,
        handled_access_net: plan.handled_net,
    };
    let attr_size = if abi >= 4 {
        std::mem::size_of::<LandlockRulesetAttr>()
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
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        let is_dir = meta.is_dir();
        let access = allowed_access_mask(*intent, is_dir, abi);
        if access == 0 {
            continue;
        }
        let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
            return Err("invalid control byte in Landlock path".to_string());
        };
        let raw_fd = unsafe { libc::open(cpath.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if raw_fd < 0 {
            continue;
        }
        let target_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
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

    if let Some(proxy_port) = plan.proxy_port {
        if abi >= 4 {
            let net_attr = LandlockNetPortAttr {
                allowed_access: LANDLOCK_ACCESS_NET_CONNECT_TCP,
                port: u64::from(proxy_port),
            };
            let added = unsafe {
                libc::syscall(
                    SYS_LANDLOCK_ADD_RULE,
                    ruleset_fd.as_raw_fd(),
                    LANDLOCK_RULE_NET_PORT,
                    &net_attr as *const LandlockNetPortAttr,
                    0u32,
                )
            };
            if added < 0 {
                return Err(format!(
                    "landlock_add_rule failed for proxy port {proxy_port}: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
    }

    let mut command = std::process::Command::new(&invocation.executable);
    command.args(&invocation.args);
    scrub(&mut command).map_err(|_| "environment scrub failed".to_string())?;
    if let Some(ref active_proxy) = proxy {
        let proxy_url = format!("http://127.0.0.1:{}", active_proxy.port());
        command.env("HTTP_PROXY", &proxy_url);
        command.env("HTTPS_PROXY", &proxy_url);
        command.env("http_proxy", &proxy_url);
        command.env("https_proxy", &proxy_url);
        command.env("ALL_PROXY", &proxy_url);
        command.env("NO_PROXY", "");
        command.env("no_proxy", "");
    }

    let raw_ruleset = ruleset_fd.as_raw_fd();
    let bpf_len = u16::try_from(bpf_insns.len())
        .map_err(|_| "seccomp filter program exceeds maximum length".to_string())?;
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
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
    drop(proxy);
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

    #[test]
    fn abi_gating_rejects_old_kernels_and_requires_6_7_for_proxy() {
        let no_net = ValidatedPolicy::from_settings(SandboxSettings::default()).unwrap();
        assert!(build_linux_plan(&no_net, Path::new("/bin/echo"), 0, None).is_err());
        let ok_5_13 = build_linux_plan(&no_net, Path::new("/bin/echo"), 1, None).unwrap();
        assert_eq!(ok_5_13.handled_net, 0);

        let with_net = ValidatedPolicy::from_settings(SandboxSettings {
            network: NetworkPolicy {
                allowed_domains: vec!["api.alpaca.markets".into()],
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();
        assert!(build_linux_plan(&with_net, Path::new("/bin/echo"), 3, Some(8080)).is_err());
        let ok_6_7 = build_linux_plan(&with_net, Path::new("/bin/echo"), 4, Some(8080)).unwrap();
        assert_eq!(
            ok_6_7.handled_net,
            LANDLOCK_ACCESS_NET_CONNECT_TCP | LANDLOCK_ACCESS_NET_BIND_TCP
        );
    }

    #[test]
    fn landlock_plan_allows_install_root_inside_denied_home_and_splits_nested_deny() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let plugin_dir = home.join("plugins").join("alpaca");
        let workspace = root.join("workspace");
        let secret = workspace.join("secret");
        let public = workspace.join("public");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        std::fs::create_dir_all(&public).unwrap();
        let exe = plugin_dir.join("plugin-bin");
        std::fs::write(&exe, b"bin").unwrap();

        let policy = ValidatedPolicy::from_settings(SandboxSettings {
            filesystem: FilesystemPolicy {
                deny_read: vec![home.display().to_string(), secret.display().to_string()],
                allow_read: vec![
                    plugin_dir.display().to_string(),
                    workspace.display().to_string(),
                ],
                allow_write: vec![public.display().to_string()],
                deny_write: vec![],
            },
            ..Default::default()
        })
        .unwrap();

        let plan = build_linux_plan(&policy, &exe, 1, None).unwrap();
        assert!(!plan.path_rules.contains_key(&home));
        assert!(plan.path_rules.get(&plugin_dir).is_some_and(|i| i.read));
        assert!(!plan.path_rules.contains_key(&workspace));
        assert!(!plan.path_rules.contains_key(&secret));
        assert!(plan
            .path_rules
            .get(&public)
            .is_some_and(|i| i.read && i.write));
    }

    #[test]
    fn seccomp_filter_blocks_all_inet_when_offline_and_udp_when_proxied() {
        let offline = build_socket_seccomp_filter(0xC000_003E, 41, false);
        assert_eq!(offline.len(), 12);
        assert_eq!(offline[2].k, SECCOMP_RET_KILL_PROCESS);
        assert!(offline.iter().any(|i| i.k == AF_INET));
        assert!(offline.iter().any(|i| i.k == AF_INET6));
        assert!(offline.iter().any(|i| i.k == AF_PACKET));

        let proxied = build_socket_seccomp_filter(0xC000_003E, 41, true);
        assert_eq!(proxied.len(), 17);
        assert!(proxied.iter().any(|i| i.k == SOCK_STREAM));
    }

    #[test]
    fn allowed_access_mask_never_assigns_dir_bits_to_regular_files() {
        let file_mask = allowed_access_mask(
            FsAccessIntent {
                read: true,
                write: true,
            },
            false,
            4,
        );
        assert_eq!(file_mask & LANDLOCK_ACCESS_FS_READ_DIR, 0);
        assert_eq!(file_mask & LANDLOCK_ACCESS_FS_MAKE_REG, 0);
        assert_ne!(file_mask & LANDLOCK_ACCESS_FS_READ_FILE, 0);
        assert_ne!(file_mask & LANDLOCK_ACCESS_FS_WRITE_FILE, 0);
        assert_ne!(file_mask & LANDLOCK_ACCESS_FS_TRUNCATE, 0);
    }
}
