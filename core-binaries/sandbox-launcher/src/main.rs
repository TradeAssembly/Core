//! Native OS sandbox & cross-platform sandbox launcher for TradeAssembly.
//!
//! Preserves `--settings <json> <executable> [args...]`, environment scrubbing,
//! and fail-closed isolation. Native in-process sandboxing runs on macOS
//! (Seatbelt + proxy) and Linux (Landlock LSM + seccomp-bpf + unprivileged
//! netns proxy bridge), with zero Node.js or npm runtime required; Windows
//! retains the bundled launcher path until a dedicated Windows CI follow-up.

#[cfg(any(target_os = "linux", test))]
#[allow(dead_code)]
mod linux;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[cfg_attr(windows, allow(dead_code))]
mod policy;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod proxy;
#[cfg(target_os = "macos")]
mod seatbelt;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[cfg(not(target_os = "windows"))]
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
#[cfg(not(target_os = "windows"))]
const NODE_RELATIVE: &str = "runtime/node/bin/node";
#[cfg(target_os = "windows")]
const NODE_RELATIVE: &str = "runtime/node/bin/node.exe";
const CLI_RELATIVE: &str = "runtime/node_modules/@anthropic-ai/sandbox-runtime/dist/cli.js";

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
struct BundlePaths {
    node: PathBuf,
    cli: PathBuf,
}

#[allow(dead_code)]
fn resolve_bundle_paths(root: &Path) -> Result<BundlePaths, ()> {
    let root = root.canonicalize().map_err(|_| ())?;
    let node = contained_file(&root, &root.join(NODE_RELATIVE))?;
    let cli = contained_file(&root, &root.join(CLI_RELATIVE))?;
    Ok(BundlePaths { node, cli })
}

#[allow(dead_code)]
fn contained_file(root: &Path, candidate: &Path) -> Result<PathBuf, ()> {
    let resolved = candidate.canonicalize().map_err(|_| ())?;
    if !resolved.starts_with(root) {
        return Err(());
    }
    if !resolved.is_file() {
        return Err(());
    }
    #[cfg(windows)]
    return windows_ordinary_path(&resolved);
    #[cfg(not(windows))]
    Ok(resolved)
}

#[cfg(any(windows, test))]
fn windows_ordinary_path(path: &Path) -> Result<PathBuf, ()> {
    let value = path.to_str().ok_or(())?;
    let ordinary = value.strip_prefix(r"\\?\").unwrap_or(value);
    let bytes = ordinary.as_bytes();
    if bytes.len() < 4
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
    {
        return Err(());
    }
    Ok(PathBuf::from(ordinary))
}

#[allow(dead_code)]
fn bundle_root(executable: &Path) -> Result<PathBuf, ()> {
    let executable = executable.canonicalize().map_err(|_| ())?;
    let bin = executable.parent().ok_or(())?;
    if bin.file_name() != Some(OsStr::new("bin")) {
        return Err(());
    }
    bin.parent().map(Path::to_path_buf).ok_or(())
}

#[allow(dead_code)]
fn forwarded_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    args.into_iter().collect()
}

#[cfg(any(windows, test))]
#[allow(dead_code)]
fn windows_cmd_argument(value: &str) -> Result<String, ()> {
    if value.is_empty()
        || value
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '%' | '!' | '^'))
    {
        return Err(());
    }
    if value
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"-_./:".contains(&c))
    {
        Ok(value.to_owned())
    } else {
        Ok(format!("\"{value}\""))
    }
}

#[cfg(any(windows, test))]
#[allow(dead_code)]
fn windows_srt_command(executable: &str, args: &[&str]) -> Result<String, ()> {
    let ordinary = executable.strip_prefix(r"\\?\").unwrap_or(executable);
    let bytes = ordinary.as_bytes();
    if bytes.len() < 4
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
    {
        return Err(());
    }
    let executable = ordinary.replace('\\', "/");
    windows_cmd_argument(&executable)?;
    let mut command = format!("\"{executable}\"");
    for arg in args {
        command.push(' ');
        command.push_str(&windows_cmd_argument(arg)?);
    }
    Ok(command)
}

#[allow(dead_code)]
fn scrubbed_environment(command: &mut Command) -> Result<(), ()> {
    command.env_clear();
    for name in [
        "HOME",
        "TMPDIR",
        "SSL_CERT",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    #[cfg(not(target_os = "windows"))]
    command.env("PATH", SYSTEM_PATH);
    #[cfg(target_os = "windows")]
    {
        let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or(())?);
        if !system.is_absolute() || !system.join("System32/cmd.exe").is_file() {
            return Err(());
        }
        for name in [
            "SystemRoot",
            "WINDIR",
            "ProgramData",
            "LOCALAPPDATA",
            "APPDATA",
            "USERPROFILE",
            "TEMP",
            "TMP",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command.env("ComSpec", system.join("System32/cmd.exe"));
        command.env(
            "PATH",
            std::env::join_paths([
                system.join("System32"),
                system.clone(),
                system.join("System32/Wbem"),
                system.join("System32/WindowsPowerShell/v1.0"),
            ])
            .map_err(|_| ())?,
        );
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) struct ParsedInvocation {
    pub(crate) settings: PathBuf,
    pub(crate) executable: PathBuf,
    pub(crate) args: Vec<OsString>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn make_absolute(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir().map_err(|e| {
        format!(
            "failed to read working directory for '{}': {e}",
            path.display()
        )
    })?;
    Ok(cwd.join(path))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn parse_invocation(args: &[OsString]) -> Result<ParsedInvocation, String> {
    if args.len() < 4 || args[1].as_os_str() != OsStr::new("--settings") {
        return Err("usage: tradeassembly-sandbox --settings <json> <executable> [args...]".into());
    }
    let settings = make_absolute(&PathBuf::from(&args[2]))?;
    let executable = make_absolute(&PathBuf::from(&args[3]))?;
    if !executable.is_file() {
        return Err("target executable unavailable".into());
    }
    Ok(ParsedInvocation {
        settings,
        executable,
        args: args[4..].to_vec(),
    })
}

#[cfg(target_os = "macos")]
fn build_macos_command(
    invocation: &ParsedInvocation,
) -> Result<(Command, Option<proxy::AllowlistProxy>), String> {
    let policy = policy::ValidatedPolicy::from_file(&invocation.settings)?;
    let proxy = if policy.needs_proxy() {
        Some(proxy::AllowlistProxy::start(policy.clone()).map_err(|_| "proxy startup failed")?)
    } else {
        None
    };
    let profile =
        seatbelt::build_profile(&policy, proxy.as_ref().map(proxy::AllowlistProxy::port))?;
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .arg("-p")
        .arg(profile)
        .arg("--")
        .arg(&invocation.executable)
        .args(&invocation.args);
    scrubbed_environment(&mut command).map_err(|_| "environment scrub failed".to_string())?;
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
    Ok((command, proxy))
}

#[cfg(target_os = "macos")]
fn run_macos(args: Vec<OsString>) -> Result<ExitCode, String> {
    let invocation = parse_invocation(&args)?;
    let (mut command, proxy) = build_macos_command(&invocation)?;
    let status = command
        .status()
        .map_err(|_| "sandbox-exec spawn failed".to_string())?;
    drop(proxy);
    Ok(status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .map(ExitCode::from)
        .unwrap_or(ExitCode::FAILURE))
}

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    match run_macos(std::env::args_os().collect()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("tradeassembly-sandbox: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).and_then(|s| s.to_str()) == Some("--linux-netns-helper") {
        return match linux::run_netns_helper(&args, &scrubbed_environment) {
            Ok(code) => code,
            Err(error) => {
                eprintln!("tradeassembly-sandbox: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match parse_invocation(&args)
        .and_then(|inv| linux::run_native_linux(&inv, &scrubbed_environment))
    {
        Ok(code) => code,
        Err(error) => {
            eprintln!("tradeassembly-sandbox: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "windows")]
fn bundled_command(args: Vec<OsString>) -> Result<Command, ()> {
    let executable = std::env::current_exe().map_err(|_| ())?;
    let root = bundle_root(&executable)?;
    let paths = resolve_bundle_paths(&root)?;
    let mut command = Command::new(paths.node);
    command.arg(paths.cli);
    let forwarded = forwarded_args(args.into_iter().skip(1));
    if forwarded.len() < 3 || forwarded[0].as_os_str() != OsStr::new("--settings") {
        return Err(());
    }
    let executable = PathBuf::from(&forwarded[2]);
    if !executable.is_absolute() || !executable.is_file() {
        return Err(());
    }
    let executable = executable.to_str().ok_or(())?;
    let arguments = forwarded[3..]
        .iter()
        .map(|argument| argument.to_str().ok_or(()))
        .collect::<Result<Vec<_>, _>>()?;
    command
        .arg("--settings")
        .arg(&forwarded[1])
        .arg("-c")
        .arg(windows_srt_command(executable, &arguments)?);
    scrubbed_environment(&mut command)?;
    Ok(command)
}

#[cfg(target_os = "windows")]
fn main() -> ExitCode {
    match bundled_command(std::env::args_os().collect())
        .and_then(|mut command| command.status().map_err(|_| ()))
    {
        Ok(status) => ExitCode::from(
            status
                .code()
                .and_then(|code| u8::try_from(code).ok())
                .unwrap_or(1),
        ),
        Err(()) => {
            eprintln!("tradeassembly-sandbox: bundled runtime unavailable");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn main() -> ExitCode {
    eprintln!("tradeassembly-sandbox: unsupported runtime platform");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn make_bundle() -> (tempfile::TempDir, PathBuf) {
        let dir = tempdir().expect("temporary bundle");
        let root = dir.path().to_path_buf();
        fs::create_dir_all(root.join("bin")).expect("bin");
        fs::create_dir_all(root.join("runtime/node/bin")).expect("node");
        fs::create_dir_all(root.join("runtime/node_modules/@anthropic-ai/sandbox-runtime/dist"))
            .expect("cli");
        fs::write(root.join("bin/tradeassembly-sandbox"), b"launcher").expect("launcher");
        fs::write(root.join(NODE_RELATIVE), b"node").expect("node file");
        fs::write(root.join(CLI_RELATIVE), b"cli").expect("cli file");
        (dir, root)
    }

    #[test]
    fn bundle_paths_resolve_from_launcher_root() {
        let (_dir, root) = make_bundle();
        let paths = resolve_bundle_paths(&root).expect("valid bundle");
        assert_eq!(paths.node, root.join(NODE_RELATIVE).canonicalize().unwrap());
        assert_eq!(paths.cli, root.join(CLI_RELATIVE).canonicalize().unwrap());
    }

    #[test]
    fn missing_dependency_fails_closed() {
        let (dir, root) = make_bundle();
        fs::remove_file(root.join(CLI_RELATIVE)).expect("remove cli");
        assert!(resolve_bundle_paths(&root).is_err());
        drop(dir);
    }

    #[cfg(unix)]
    #[test]
    fn dependency_symlink_escape_fails_closed() {
        let (_dir, root) = make_bundle();
        let outside = tempdir().expect("outside");
        let outside_cli = outside.path().join("cli.js");
        fs::write(&outside_cli, b"cli").expect("outside cli");
        fs::remove_file(root.join(CLI_RELATIVE)).expect("remove cli");
        std::os::unix::fs::symlink(&outside_cli, root.join(CLI_RELATIVE)).expect("symlink");
        assert!(resolve_bundle_paths(&root).is_err());
    }

    #[test]
    fn arguments_preserve_spaces_and_metacharacters() {
        let args = vec![
            OsString::from("--label"),
            OsString::from("two words; $HOME && echo unsafe"),
            OsString::from("quotes='\" and \\slashes"),
        ];
        assert_eq!(forwarded_args(args.clone()), args);
    }

    #[test]
    fn windows_srt_command_quotes_absolute_path_and_shell_arguments() {
        assert_eq!(
            windows_srt_command(
                r"\\?\C:\Program Files\TradeAssembly\node.exe",
                &["--eval", "process.exit(0)", "argument with spaces & ; intact"],
            ),
            Ok("\"C:/Program Files/TradeAssembly/node.exe\" --eval \"process.exit(0)\" \"argument with spaces & ; intact\"".into())
        );
        for unsafe_value in ["x%PATH%", "x!var!", "x^&", "x\"&exit", "x\nexit"] {
            assert!(windows_srt_command(
                r"C:\Program Files\TradeAssembly\node.exe",
                &[unsafe_value]
            )
            .is_err());
        }
        assert!(windows_srt_command(r"\\server\share\node.exe", &[]).is_err());
    }

    #[test]
    fn windows_verbatim_bundle_path_is_only_used_for_containment() {
        assert_eq!(
            windows_ordinary_path(Path::new(r"\\?\D:\bundle\runtime\node\bin\node.exe")),
            Ok(PathBuf::from(r"D:\bundle\runtime\node\bin\node.exe"))
        );
        assert!(windows_ordinary_path(Path::new(r"\\?\UNC\server\bundle\node.exe")).is_err());
    }

    #[test]
    fn launcher_drops_injection_and_credential_environment() {
        let mut command = Command::new("not-executed");
        command.env("NODE_OPTIONS", "fixture-injection");
        command.env("AWS_SECRET_ACCESS_KEY", "fixture-not-a-secret");
        command.env("PATH", "fixture-untrusted-path");
        scrubbed_environment(&mut command).expect("native system environment");
        let names: Vec<_> = command.get_envs().map(|(name, _)| name).collect();
        assert!(!names.contains(&OsStr::new("NODE_OPTIONS")));
        assert!(!names.contains(&OsStr::new("AWS_SECRET_ACCESS_KEY")));
        assert!(command
            .get_envs()
            .any(|(name, value)| name == "PATH"
                && value != Some(OsStr::new("fixture-untrusted-path"))));
    }

    #[test]
    fn proxy_policy_rejects_private_and_metadata_ips() {
        use std::net::{IpAddr, Ipv4Addr};
        let policy = policy::ValidatedPolicy::from_settings(policy::SandboxSettings {
            network: policy::NetworkPolicy {
                allowed_domains: vec!["example.com".into(), "127.0.0.1".into()],
                denied_domains: vec!["blocked.example.com".into()],
                allow_unix_sockets: vec![],
                allow_local_binding: true,
            },
            filesystem: Default::default(),
            allow_apple_events: false,
        })
        .unwrap();
        assert!(policy.is_host_allowed("example.com"));
        assert!(!policy.is_host_allowed("blocked.example.com"));
        assert!(!policy.is_ip_allowed("example.com", IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))));
        assert!(!policy.is_ip_allowed("example.com", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        assert!(!policy.is_ip_allowed("example.com", IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200))));
        assert!(policy.is_ip_allowed("example.com", IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))));
        assert!(policy.is_ip_allowed("127.0.0.1", IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
        assert!(!policy.is_ip_allowed("example.com", IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn make_absolute_anchors_relative_paths_without_following_symlinks() {
        let abs = make_absolute(Path::new("rel/bin/python3")).expect("abs");
        assert!(abs.is_absolute());
        assert!(abs.ends_with("rel/bin/python3"));
    }

    #[cfg(target_os = "macos")]
    mod macos_seatbelt_tests {
        use super::*;
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;

        fn make_script(dir: &Path, name: &str, body: &str) -> PathBuf {
            let p = dir.join(name);
            fs::write(&p, body).unwrap();
            let mut perms = fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&p, perms).unwrap();
            p
        }

        fn write_settings(dir: &Path, value: serde_json::Value) -> PathBuf {
            let path = dir.join("settings.json");
            fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            path
        }

        #[test]
        fn seatbelt_preserves_arguments_and_metacharacters() {
            let tmp = tempdir().unwrap();
            let settings = write_settings(
                tmp.path(),
                serde_json::json!({
                    "network": { "allowedDomains": [], "deniedDomains": [], "allowUnixSockets": [], "allowLocalBinding": false },
                    "filesystem": { "denyRead": [], "allowRead": [], "allowWrite": [], "denyWrite": [] },
                    "allowAppleEvents": false
                }),
            );
            let invocation = ParsedInvocation {
                settings,
                executable: PathBuf::from("/bin/echo"),
                args: vec![OsString::from("two words; $HOME && 'single' \"double\"")],
            };
            let (mut cmd, proxy) = build_macos_command(&invocation).unwrap();
            let out = cmd.output().unwrap();
            drop(proxy);
            assert!(
                out.status.success(),
                "stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim_end(),
                "two words; $HOME && 'single' \"double\""
            );
        }

        #[test]
        fn seatbelt_enforces_nested_read_and_write_rules() {
            let tmp = tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let denied_dir = root.join("home");
            let allowed_sub = denied_dir.join("plugin");
            let write_ok = root.join("writable");
            let write_blocked = write_ok.join("sealed");
            fs::create_dir_all(&allowed_sub).unwrap();
            fs::create_dir_all(&write_blocked).unwrap();
            fs::write(denied_dir.join("secret.txt"), "top-secret").unwrap();
            fs::write(allowed_sub.join("plugin.txt"), "plugin-ok").unwrap();
            let probe = make_script(
                &root,
                "fs_probe.sh",
                &format!(
                    "#!/bin/sh\nset -e\ncat \"{}\" >/dev/null\nif cat \"{}\" >/dev/null 2>&1; then exit 11; fi\necho ok > \"{}/out.txt\"\nif (echo bad > \"{}/nope.txt\") 2>/dev/null; then exit 12; fi\n",
                    allowed_sub.join("plugin.txt").display(),
                    denied_dir.join("secret.txt").display(),
                    write_ok.display(),
                    write_blocked.display(),
                ),
            );
            let settings = write_settings(
                &root,
                serde_json::json!({
                    "network": { "allowedDomains": [], "deniedDomains": [], "allowUnixSockets": [], "allowLocalBinding": false },
                    "filesystem": {
                        "denyRead": [denied_dir],
                        "allowRead": [allowed_sub],
                        "allowWrite": [write_ok],
                        "denyWrite": [write_blocked]
                    },
                    "allowAppleEvents": false
                }),
            );
            let (mut cmd, proxy) = build_macos_command(&ParsedInvocation {
                settings,
                executable: probe,
                args: vec![],
            })
            .unwrap();
            let out = cmd.output().unwrap();
            drop(proxy);
            assert!(
                out.status.success(),
                "fs sandbox failed (code {:?}): {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                fs::read_to_string(write_ok.join("out.txt")).unwrap().trim(),
                "ok"
            );
            assert!(!write_blocked.join("nope.txt").exists());
        }

        #[test]
        fn seatbelt_denies_undeclared_direct_network_and_routes_allowlisted_proxy_traffic() {
            let tmp = tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();

            // 1. Direct connection without allowedDomains fails closed.
            let listener1 = TcpListener::bind("127.0.0.1:0").unwrap();
            listener1.set_nonblocking(true).unwrap();
            let addr1 = listener1.local_addr().unwrap();
            let deny_script = make_script(
                &root,
                "deny_net.sh",
                &format!("#!/bin/sh\nexec /usr/bin/curl --silent --show-error --max-time 1 http://{addr1}/\n"),
            );
            let deny_settings = write_settings(
                &root,
                serde_json::json!({
                    "network": { "allowedDomains": [], "deniedDomains": [], "allowUnixSockets": [], "allowLocalBinding": false },
                    "filesystem": { "denyRead": [], "allowRead": [], "allowWrite": [], "denyWrite": [] },
                    "allowAppleEvents": false
                }),
            );
            let (mut deny_cmd, deny_proxy) = build_macos_command(&ParsedInvocation {
                settings: deny_settings,
                executable: deny_script,
                args: vec![],
            })
            .unwrap();
            let deny_out = deny_cmd.output().unwrap();
            drop(deny_proxy);
            assert!(!deny_out.status.success());
            assert!(
                listener1.accept().is_err(),
                "undeclared loopback request escaped sandbox"
            );

            // 2. Allowlisted loopback traffic succeeds through proxy while non-allowlisted host is denied (403).
            let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr2 = listener2.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (mut conn, _) = listener2.accept().unwrap();
                let mut buf = [0u8; 512];
                let _ = conn.read(&mut buf);
                conn.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                )
                .unwrap();
            });
            let proxy_script = make_script(
                &root,
                "proxy_net.sh",
                &format!(
                    "#!/bin/sh\nset -e\nRESP=$(/usr/bin/curl --fail --silent --show-error --max-time 3 http://{addr2}/ok)\n[ \"$RESP\" = \"ok\" ]\nif /usr/bin/curl --fail --silent --max-time 2 http://denied.example/ >/dev/null 2>&1; then exit 22; fi\n"
                ),
            );
            let allow_settings = write_settings(
                &root,
                serde_json::json!({
                    "network": { "allowedDomains": ["127.0.0.1"], "deniedDomains": [], "allowUnixSockets": [], "allowLocalBinding": true },
                    "filesystem": { "denyRead": [], "allowRead": [], "allowWrite": [], "denyWrite": [] },
                    "allowAppleEvents": false
                }),
            );
            let (mut allow_cmd, allow_proxy) = build_macos_command(&ParsedInvocation {
                settings: allow_settings,
                executable: proxy_script,
                args: vec![],
            })
            .unwrap();
            let allow_out = allow_cmd.output().unwrap();
            drop(allow_proxy);
            server.join().unwrap();
            assert!(
                allow_out.status.success(),
                "proxy test failed (code {:?}): {}",
                allow_out.status.code(),
                String::from_utf8_lossy(&allow_out.stderr)
            );
        }
    }
}
