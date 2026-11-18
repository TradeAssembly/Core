// Copyright (c) 2026 OptionLab LLC. All rights reserved.

use crate::{atomic_json, digest, executable, extract, read_json, verify_bundle, Release, Result};
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
#[cfg(not(windows))]
use std::fs::OpenOptions;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

struct OwnedPolicy(Child);
impl Drop for OwnedPolicy {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn bounded_output(command: &mut Command) -> Result<(bool, Value)> {
    let output = tempfile::tempfile().map_err(|_| "command_capture_unavailable")?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            output
                .try_clone()
                .map_err(|_| "command_capture_unavailable")?,
        ))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "command_launch_failed")?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("command_timeout_or_wait_failed".into());
            }
        }
    };
    if output
        .metadata()
        .map_err(|_| "command_capture_failed")?
        .len()
        > 1_048_576
    {
        return Err("command_output_limit".into());
    }
    use std::io::{Read, Seek};
    let mut output = output;
    output.rewind().map_err(|_| "command_capture_failed")?;
    let mut bytes = Vec::new();
    output
        .take(1_048_577)
        .read_to_end(&mut bytes)
        .map_err(|_| "command_capture_failed")?;
    let value = serde_json::from_slice(&bytes).map_err(|_| "command_result_invalid")?;
    Ok((status.success(), value))
}

#[cfg(windows)]
fn bounded_status(command: &mut Command, timeout: std::time::Duration) -> Result<bool> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "windows_sandbox_setup_launch_failed")?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("windows_sandbox_setup_timeout_or_wait_failed".into());
            }
        }
    }
}

#[cfg(any(windows, test))]
fn windows_srt_install_needed(status: &Value) -> Result<bool> {
    let exists = status["user"]["user"]["exists"]
        .as_bool()
        .ok_or("windows_sandbox_status_invalid")?;
    let credential = status["user"]["cred_present"]
        .as_bool()
        .ok_or("windows_sandbox_status_invalid")?;
    let wfp = status["wfp"]["state"]
        .as_str()
        .ok_or("windows_sandbox_status_invalid")?;
    if !exists {
        // A non-elevated caller may not inspect WFP at all.
        return if !credential && matches!(wfp, "absent" | "cannot-read") {
            Ok(true)
        } else {
            Err("windows_sandbox_partial_install_requires_repair".into())
        };
    }
    if credential && matches!(wfp, "installed" | "cannot-read") {
        // A shared machine account already exists. Never rotate its password
        // during an ordinary TradeAssembly install or upgrade.
        return Ok(false);
    }
    Err("windows_sandbox_existing_install_requires_repair".into())
}

#[cfg(any(windows, test))]
fn windows_srt_port_range(status: &Value) -> Result<Option<[u16; 2]>> {
    let raw = &status["wfp"]["port_range"];
    if raw.is_null() {
        return Ok(None);
    }
    let ports = raw.as_array().ok_or("windows_sandbox_port_range_invalid")?;
    if ports.len() != 2 {
        return Err("windows_sandbox_port_range_invalid".into());
    }
    let lo = u16::try_from(
        ports[0]
            .as_u64()
            .ok_or("windows_sandbox_port_range_invalid")?,
    )
    .map_err(|_| "windows_sandbox_port_range_invalid")?;
    let hi = u16::try_from(
        ports[1]
            .as_u64()
            .ok_or("windows_sandbox_port_range_invalid")?,
    )
    .map_err(|_| "windows_sandbox_port_range_invalid")?;
    if lo == 0 || hi < lo || hi - lo > 64 {
        return Err("windows_sandbox_port_range_invalid".into());
    }
    Ok(Some([lo, hi]))
}

#[cfg(windows)]
fn windows_srt_range_bindable(range: [u16; 2]) -> bool {
    let mut reserved = Vec::new();
    for port in range[0]..=range[1] {
        match std::net::TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => reserved.push(listener),
            Err(_) => return false,
        }
    }
    reserved.len() == usize::from(range[1] - range[0] + 1)
}

#[cfg(windows)]
fn choose_windows_srt_port_range() -> Result<[u16; 2]> {
    for range in [
        [60080, 60089],
        [40080, 40089],
        [40090, 40099],
        [40100, 40109],
    ] {
        if windows_srt_range_bindable(range) {
            return Ok(range);
        }
    }
    Err("windows_sandbox_no_available_proxy_port_range".into())
}

#[cfg(any(windows, test))]
fn stored_windows_srt_port_range(root: &Path) -> Result<Option<[u16; 2]>> {
    let record_path = root.join("windows-srt.json");
    let record = if record_path.exists() {
        let record: Value = read_json(&record_path)?;
        if record["schemaVersion"] != 1 {
            return Err("windows_sandbox_port_range_record_invalid".into());
        }
        Some(
            windows_srt_port_range(&json!({"wfp":{"port_range":record["portRange"]}}))?
                .ok_or("windows_sandbox_port_range_record_invalid")?,
        )
    } else {
        None
    };
    let config_path = root.join("state/local/runtime.json");
    let config = if config_path.exists() {
        let config: Value = read_json(&config_path)?;
        windows_srt_port_range(
            &json!({"wfp":{"port_range":config["pluginSandboxWindowsProxyPortRange"]}}),
        )?
    } else {
        None
    };
    if record.is_some() && config.is_some() && record != config {
        return Err("windows_sandbox_port_range_changed".into());
    }
    Ok(record.or(config))
}

#[cfg(windows)]
struct WindowsSrtReady {
    provisioned_now: bool,
    port_range: [u16; 2],
}

#[cfg(windows)]
fn ensure_windows_srt(bundle: &Path, root: &Path) -> Result<WindowsSrtReady> {
    let srt = bundle
        .join("runtime/node_modules/@anthropic-ai/sandbox-runtime/vendor/srt-win/x64/srt-win.exe");
    let read_status = || -> Result<Value> {
        let (success, status) = bounded_output(Command::new(&srt).arg("status"))?;
        if !success {
            return Err("windows_sandbox_status_unavailable".into());
        }
        Ok(status)
    };
    let before = read_status()?;
    let provisioned_now = windows_srt_install_needed(&before)?;
    let stored = stored_windows_srt_port_range(root)?;
    let observed = windows_srt_port_range(&before)?;
    if stored.is_some() && observed.is_some() && stored != observed {
        return Err("windows_sandbox_port_range_changed".into());
    }
    let port_range = if provisioned_now {
        if let Some(stored) = stored {
            if !windows_srt_range_bindable(stored) {
                return Err("windows_sandbox_recorded_proxy_range_unavailable".into());
            }
            stored
        } else {
            choose_windows_srt_port_range()?
        }
    } else {
        observed.or(stored).unwrap_or([60080, 60089])
    };
    if provisioned_now {
        // Persist before UAC: retry after cancellation or a process crash
        // cannot silently select another machine-level WFP range.
        if stored.is_none() {
            atomic_json(
                &root.join("windows-srt.json"),
                &json!({"schemaVersion":1,"portRange":port_range}),
            )?;
        }
        let node = bundle.join(executable("runtime/node/bin/node"));
        let cli = bundle.join("runtime/node_modules/@anthropic-ai/sandbox-runtime/dist/cli.js");
        let installed = bounded_status(
            Command::new(node)
                .arg(cli)
                .arg("windows-install")
                .arg("--proxy-port-range")
                .arg(format!("{}-{}", port_range[0], port_range[1])),
            std::time::Duration::from_secs(180),
        )?;
        if !installed {
            return Err("windows_sandbox_setup_failed_or_cancelled".into());
        }
    }
    let after = read_status()?;
    if windows_srt_install_needed(&after)? {
        return Err("windows_sandbox_setup_unverified".into());
    }
    if let Some(actual) = windows_srt_port_range(&after)? {
        if actual != port_range {
            return Err("windows_sandbox_port_range_changed".into());
        }
    }
    // A non-elevated status check may report WFP as `cannot-read`. SRT's
    // initialize() makes a behavioral egress-fence probe, so exercise the
    // actual bundled launcher before recording a runnable installation.
    let mut settings = tempfile::NamedTempFile::new_in(root)
        .map_err(|_| "windows_sandbox_probe_config_unavailable")?;
    let config = json!({
        "network":{"allowedDomains":[],"deniedDomains":[],"strictAllowlist":true,"allowUnixSockets":[],"allowLocalBinding":false},
        "filesystem":{"denyRead":[],"allowRead":[bundle],"allowWrite":[],"denyWrite":[]},
        "windows":{"proxyPortRange":port_range},
        "enableWeakerNestedSandbox":false,"enableWeakerNetworkIsolation":false,"allowAppleEvents":false
    });
    use std::io::Write;
    settings
        .write_all(
            &serde_json::to_vec(&config).map_err(|_| "windows_sandbox_probe_config_invalid")?,
        )
        .and_then(|_| settings.flush())
        .map_err(|_| "windows_sandbox_probe_config_unavailable")?;
    let launcher = bundle.join(executable("bin/tradeassembly-sandbox"));
    let node = bundle.join(executable("runtime/node/bin/node"));
    let ready = bounded_status(
        Command::new(launcher)
            .current_dir(bundle)
            .arg("--settings")
            .arg(settings.path())
            .arg(node)
            .args(["--eval", "process.exit(0)"]),
        std::time::Duration::from_secs(45),
    )?;
    if !ready {
        return Err("windows_sandbox_readiness_failed".into());
    }
    if stored.is_none() && !provisioned_now {
        atomic_json(
            &root.join("windows-srt.json"),
            &json!({"schemaVersion":1,"portRange":port_range}),
        )?;
    }
    Ok(WindowsSrtReady {
        provisioned_now,
        port_range,
    })
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Installed {
    pub schema_version: u32,
    pub current: Release,
    pub previous: Option<Release>,
    pub warden_port: u16,
}

pub fn host_target() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok(crate::TARGETS[0]),
        ("macos", "x86_64") => Ok(crate::TARGETS[1]),
        ("linux", "x86_64") => Ok(crate::TARGETS[2]),
        ("linux", "aarch64") => Ok(crate::TARGETS[3]),
        ("windows", "x86_64") => Ok(crate::TARGETS[4]),
        _ => Err("platform_unsupported".into()),
    }
}

pub fn default_root() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Ok(
            PathBuf::from(std::env::var_os("HOME").ok_or("home_unavailable")?)
                .join("Library/Application Support/TradeAssembly"),
        )
    }
    #[cfg(target_os = "linux")]
    {
        Ok(std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or(
                PathBuf::from(std::env::var_os("HOME").ok_or("home_unavailable")?)
                    .join(".local/share"),
            )
            .join("tradeassembly"))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(
            PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("home_unavailable")?)
                .join("TradeAssembly"),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err("platform_unsupported".into())
    }
}

fn private_dir(path: &Path) -> Result<()> {
    #[cfg(windows)]
    return crate::windows_private::ensure_directory(path)
        .map_err(|_| "install_permissions_failed".into());
    #[cfg(not(windows))]
    {
        fs::create_dir_all(path).map_err(|_| "install_directory_failed")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|_| "install_permissions_failed")?;
        }
        Ok(())
    }
}

fn root_path(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("installation_root_must_be_absolute".into());
    }
    // Canonicalize the existing parent (macOS /var is a system link); the owned
    // root itself and its children must not be links.
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_dir()) {
        return Err("installation_root_unsafe".into());
    }
    if path.exists() {
        let marker = path.join("distribution-owner.json");
        if !marker.exists()
            && fs::read_dir(path)
                .map_err(|_| "installation_inspection_failed")?
                .next()
                .is_some()
        {
            return Err("installation_root_not_owned_choose_empty_directory".into());
        }
        if marker.exists() {
            let owner: Value = read_json(&marker)?;
            if owner != json!({"schemaVersion":"tradeassembly.distribution-owner.v1"}) {
                return Err("installation_owner_invalid".into());
            }
        }
    }
    private_dir(path)?;
    let root = path
        .canonicalize()
        .map_err(|_| "installation_root_unavailable")?;
    if !root.join("distribution-owner.json").exists() {
        atomic_json(
            &root.join("distribution-owner.json"),
            &json!({"schemaVersion":"tradeassembly.distribution-owner.v1"}),
        )?;
    }
    for entry in walkdir::WalkDir::new(&root)
        .follow_links(false)
        .max_depth(3)
    {
        let entry = entry.map_err(|_| "installation_inspection_failed")?;
        // Links are permitted only in immutable, verified payloads.
        if entry.file_type().is_symlink()
            && (entry.depth() <= 2
                || !entry.path().is_file()
                || !entry.path().starts_with(root.join("versions")))
        {
            return Err("installation_link_forbidden".into());
        }
    }
    Ok(root)
}

fn lock(root: &Path, exclusive: bool) -> Result<File> {
    let path = root.join("distribution.lock");
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
        return Err("installation_lock_unsafe".into());
    }
    #[cfg(not(windows))]
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|_| "installation_lock_unavailable")?;
    #[cfg(windows)]
    let file =
        crate::windows_private::open_lock(&path).map_err(|_| "installation_lock_unavailable")?;
    let outcome = if exclusive {
        file.try_lock_exclusive()
    } else {
        FileExt::try_lock_shared(&file)
    };
    outcome.map_err(|_| "rig_running_or_installation_busy")?;
    Ok(file)
}

pub fn stopped_database(path: &Path, now_ms: i64) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "state_database_unavailable")?;
    db.busy_timeout(std::time::Duration::from_millis(100))
        .map_err(|_| "state_database_busy")?;
    let exists = |name: &str| -> Result<bool> {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [name],
            |r| r.get(0),
        )
        .map_err(|_| "state_schema_invalid".into())
    };
    if !exists("tradeassembly_kv")? {
        return Err("state_schema_unknown".into());
    }
    let mut statement = db.prepare("SELECT namespace, value_json FROM tradeassembly_kv WHERE namespace IN ('execution_activations','execution_runs','agent_deployments','agent_runs','agent_active_runs')").map_err(|_| "state_schema_invalid")?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|_| "state_read_failed")?;
    for row in rows {
        let (namespace, encoded) = row.map_err(|_| "state_read_failed")?;
        let value: Value = serde_json::from_str(&encoded).map_err(|_| "state_record_invalid")?;
        let state = match namespace.as_str() {
            "agent_deployments" => value.pointer("/deployment/desiredState"),
            "agent_runs" => value.pointer("/run/state"),
            _ => value.get("state"),
        }
        .and_then(Value::as_str)
        .ok_or("state_record_unknown")?;
        let inactive = match namespace.as_str() {
            "agent_deployments" => matches!(state, "stopped" | "paused" | "draft"),
            "agent_runs" | "agent_active_runs" => matches!(
                state,
                "completed"
                    | "failed"
                    | "stopped"
                    | "paused"
                    | "expired"
                    | "cancelled"
                    | "interrupted"
                    | "reconciled"
            ),
            _ => matches!(
                state,
                "stopped" | "paused" | "completed" | "failed" | "cancelled" | "draft"
            ),
        };
        if !inactive {
            return Err("rig_has_active_or_unknown_execution_state".into());
        }
    }
    if exists("runtime_leases")? {
        let leases: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM runtime_leases WHERE expires_at_ms > ?1",
                [now_ms],
                |r| r.get(0),
            )
            .map_err(|_| "lease_schema_invalid")?;
        if leases > 0 {
            return Err("rig_has_unexpired_lease".into());
        }
    }
    Ok(())
}

fn stopped(root: &Path) -> Result<()> {
    let config_path = root.join("state/local/runtime.json");
    if config_path.exists() {
        let config: Value = read_json(&config_path)?;
        if ["postgresUrlRef", "natsUrlRef"]
            .iter()
            .any(|key| config.get(*key).is_some_and(|value| !value.is_null()))
        {
            return Err("upgrade_external_state_requires_qualified_migration".into());
        }
    }
    // Inspect only executable paths. Never read/emit command lines or environments.
    // macOS /var and /private/var (and Windows canonical path prefixes) may
    // describe the same installation. Compare resolved paths on both sides.
    let canonical_root = root.canonicalize().map_err(|_| "state_inspection_failed")?;
    let system = sysinfo::System::new_all();
    if system
        .processes()
        .values()
        .filter_map(|p| p.exe())
        .filter_map(|path| path.canonicalize().ok())
        .any(|path| {
            path.starts_with(canonical_root.join("versions"))
                || path.starts_with(canonical_root.join("authority"))
        })
    {
        return Err("rig_process_running_stop_owned_services_first".into());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "clock_unavailable")?
        .as_millis();
    let now = i64::try_from(now).map_err(|_| "clock_unavailable")?;
    let state = root.join("state/local");
    // Discover actual SQLite files without assuming a developer's filename.
    for entry in walkdir::WalkDir::new(&state)
        .follow_links(false)
        .max_depth(2)
    {
        let entry = entry.map_err(|_| "state_inspection_failed")?;
        if entry.file_type().is_symlink() {
            return Err("state_link_forbidden".into());
        }
        if entry.file_type().is_file() {
            let mut f = File::open(entry.path()).map_err(|_| "state_read_failed")?;
            let mut header = [0; 16];
            if std::io::Read::read_exact(&mut f, &mut header).is_ok()
                && &header == b"SQLite format 3\0"
            {
                // Policy database has a different schema; validate it separately.
                let db =
                    Connection::open_with_flags(entry.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
                        .map_err(|_| "state_database_unavailable")?;
                let core: bool = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='tradeassembly_kv')",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|_| "state_schema_invalid")?;
                if core {
                    stopped_database(entry.path(), now)?;
                } else if entry.file_name() != "warden.sqlite" {
                    return Err("state_database_schema_unknown".into());
                }
            }
        }
    }
    Ok(())
}

fn installed(root: &Path) -> Result<Option<Installed>> {
    let path = root.join("installed.json");
    if !path.exists() {
        return Ok(None);
    }
    let state: Installed = read_json(&path)?;
    state.current.validate()?;
    if state.schema_version != 1 || state.warden_port == 0 {
        return Err("installation_record_invalid".into());
    }
    if let Some(previous) = &state.previous {
        previous.validate()?;
    }
    Ok(Some(state))
}

fn compatible(old: &Release, new: &Release) -> Result<()> {
    compatible_shape(old, new)?;
    if old.warden_sha256 != new.warden_sha256 && !f2_mac_authority_transition(old, new) {
        return Err("upgrade_requires_qualified_authority_or_state_migration".into());
    }
    Ok(())
}
fn compatible_shape(old: &Release, new: &Release) -> Result<()> {
    if old.target != new.target || old.state_compatibility != new.state_compatibility {
        return Err("upgrade_requires_qualified_authority_or_state_migration".into());
    }
    Ok(())
}
// Both payloads must already pass their exact manifest/release bindings. No
// caller-provided migration flag or descriptor can waive changed authority code.
fn compatible_payloads(root: &Path, old: &Release, new: &Release) -> Result<()> {
    compatible_shape(old, new)?;
    if compatible(old, new).is_ok() {
        return Ok(());
    }
    if old.target != "aarch64-apple-darwin" {
        return Err("authority_signature_transition_target_rejected".into());
    }
    let old_payload = root.join("versions").join(&old.archive_sha256);
    let new_payload = root.join("versions").join(&new.archive_sha256);
    verify_bundle(&old_payload, old)?;
    verify_bundle(&new_payload, new)?;
    let old_bytes = authority_bytes(&old_payload.join("bin/warden"), &old.warden_sha256)?;
    let new_bytes = authority_bytes(&new_payload.join("bin/warden"), &new.warden_sha256)?;
    crate::macho_derivation::verify(&old_bytes, &new_bytes)?;
    Ok(())
}
fn authority_bytes(path: &Path, expected: &str) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path).map_err(|_| "authority_derivation_input_missing")?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 512 * 1024 * 1024 {
        return Err("authority_derivation_input_invalid".into());
    }
    let bytes = fs::read(path).map_err(|_| "authority_derivation_input_missing")?;
    use sha2::{Digest, Sha256};
    if bytes.len() > 512 * 1024 * 1024 || format!("{:x}", Sha256::digest(&bytes)) != expected {
        return Err("authority_derivation_digest_mismatch".into());
    }
    Ok(bytes)
}

const F2_MAC_BASELINE_WARDEN: &str =
    "84738d401b7442c743de7fe736d61199a82fe1f89c405a0e0135cc1bd915acce";
const F2_MAC_GITHUB_WARDEN: &str =
    "1fb42d13f2ef46f3232daddfa6358553218978832501df9c8299aa3ee02878f8";
const F2_MAC_PUBLIC_WARDEN: &str =
    "2006a69e1d78165a9c022498214d396a7cbe8fe922993321e534ed7e3eb9c4c8";
// This exact development binary passed a bidirectional authority-state check.
const F2_MAC_SECURITY_CANDIDATE_WARDEN: &str =
    "7b4476a979f0b740606c42ed81423d0ff491c26c48ac093ea12d2b4bfb36505c";

fn f2_mac_authority_transition(old: &Release, new: &Release) -> bool {
    old.target == "aarch64-apple-darwin"
        && new.target == old.target
        && [
            (F2_MAC_BASELINE_WARDEN, F2_MAC_GITHUB_WARDEN),
            (F2_MAC_GITHUB_WARDEN, F2_MAC_BASELINE_WARDEN),
            (F2_MAC_PUBLIC_WARDEN, F2_MAC_SECURITY_CANDIDATE_WARDEN),
            (F2_MAC_SECURITY_CANDIDATE_WARDEN, F2_MAC_PUBLIC_WARDEN),
        ]
        .contains(&(old.warden_sha256.as_str(), new.warden_sha256.as_str()))
}

fn pending_transition(root: &Path, next: &Installed) -> Result<()> {
    let path = root.join("pending.json");
    if path.exists() {
        let pending: Installed = read_json(&path)?;
        if pending != *next {
            return Err("different_installation_transaction_pending".into());
        }
    } else {
        atomic_json(&path, next)?;
    }
    Ok(())
}

fn recover_committed_transition(root: &Path, current: &Installed) -> Result<bool> {
    let path = root.join("pending.json");
    if !path.exists() || read_json::<Installed>(&path)? != *current {
        return Ok(false);
    }
    // The pointer is committed only after preparation succeeds. A crash
    // between that write and journal cleanup must preserve its previous slot.
    verify_installed(root, current)?;
    remove_pending(root)?;
    Ok(true)
}

/// Retry a single, fully pinned authority transition after the stopped-rig
/// check. The pending record is durable before this is called; no runtime may
/// launch until the new installation pointer is committed.
fn transition_mac_authority(root: &Path, old: &Release, new: &Release, port: u16) -> Result<()> {
    compatible_payloads(root, old, new)?;
    let old_payload = root.join("versions").join(&old.archive_sha256);
    let new_payload = root.join("versions").join(&new.archive_sha256);
    verify_bundle(&old_payload, old)?;
    verify_bundle(&new_payload, new)?;
    let authority = root.join(executable("authority/bin/warden"));
    let metadata = fs::symlink_metadata(&authority).map_err(|_| "installed_authority_changed")?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("installed_authority_changed".into());
    }
    let observed = digest(&authority)?;
    if observed != old.warden_sha256 && observed != new.warden_sha256 {
        return Err("installed_authority_changed".into());
    }
    // The previous attempt may have stopped after any one atomic write.
    // Accept only the old/new authority and sandbox bindings, never a third
    // path, digest, port, or altered secret material.
    let mut binding_valid = false;
    for sandbox_release in [old, new] {
        for authority_release in [old, new] {
            let mut record = Installed {
                schema_version: 1,
                current: sandbox_release.clone(),
                previous: None,
                warden_port: port,
            };
            record.current.warden_sha256 = authority_release.warden_sha256.clone();
            if verify_prepared(root, &record).is_ok() {
                binding_valid = true;
            }
        }
    }
    if !binding_valid {
        return Err("local_authority_binding_changed".into());
    }
    if observed == old.warden_sha256 {
        #[cfg(not(target_os = "macos"))]
        return Err("authority_transition_host_unsupported".into());
        #[cfg(target_os = "macos")]
        {
            let replacement = new_payload.join(executable("bin/warden"));
            if digest(&replacement)? != new.warden_sha256 {
                return Err("authority_transition_payload_changed".into());
            }
            let parent = authority.parent().ok_or("authority_install_failed")?;
            let staged =
                tempfile::NamedTempFile::new_in(parent).map_err(|_| "authority_install_failed")?;
            fs::copy(&replacement, staged.path()).map_err(|_| "authority_install_failed")?;
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(staged.path(), fs::Permissions::from_mode(0o700))
                .map_err(|_| "authority_install_failed")?;
            staged
                .as_file()
                .sync_all()
                .map_err(|_| "authority_install_failed")?;
            staged
                .persist(&authority)
                .map_err(|_| "authority_install_failed")?;
            File::open(parent)
                .and_then(|dir| dir.sync_all())
                .map_err(|_| "authority_install_failed")?;
        }
    }
    if digest(&authority)? != new.warden_sha256 {
        return Err("installed_authority_changed".into());
    }
    let state = root.join("state/local");
    let local_path = state.join("installation.json");
    let mut local: Value = read_json(&local_path)?;
    local["sha256"] = json!(new.warden_sha256);
    atomic_json(&local_path, &local)?;
    let config_path = state.join("runtime.json");
    let mut config: Value = read_json(&config_path)?;
    config["pluginSandboxCommand"] = json!(new_payload
        .join(executable("bin/tradeassembly-sandbox"))
        .to_str()
        .ok_or("installation_path_invalid")?);
    atomic_json(&config_path, &config)?;
    verify_prepared(
        root,
        &Installed {
            schema_version: 1,
            current: new.clone(),
            previous: Some(old.clone()),
            warden_port: port,
        },
    )
}

fn prepare_peps(runtime: &Path, payload: &Path, state: &Path) -> Result<PathBuf> {
    let manifest: Value = read_json(&payload.join("bundle.json"))?;
    let capability = &manifest["nativeInputs"]["localPolicyPreparation"];
    if capability.is_null() {
        return Ok(state.join("peps.json"));
    }
    use crate::native::LOCAL_POLICY_PREPARE_V1;
    if capability != LOCAL_POLICY_PREPARE_V1 {
        return Err("runtime_policy_preparation_unsupported".into());
    }
    let mut command = Command::new(runtime);
    command
        .args(["policy", "prepare", "--state-dir"])
        .arg(state);
    let (success, receipt) = bounded_output(&mut command)?;
    if !success || receipt["ok"] != true || receipt["schemaVersion"] != LOCAL_POLICY_PREPARE_V1 {
        return Err("runtime_policy_preparation_failed_no_pointer_changed".into());
    }
    let relative = Path::new(
        receipt["pepsPath"]
            .as_str()
            .ok_or("runtime_peps_path_invalid")?,
    );
    crate::relative(relative)?;
    let peps = state.join(relative);
    if relative.file_name().and_then(|name| name.to_str()) != Some("peps.json")
        || peps
            .canonicalize()
            .map_err(|_| "runtime_peps_path_invalid")?
            != peps
    {
        return Err("runtime_peps_path_invalid".into());
    }
    Ok(peps)
}

fn prepare(
    root: &Path,
    release: &Release,
    port: u16,
    windows_range: Option<[u16; 2]>,
) -> Result<()> {
    let payload = root.join("versions").join(&release.archive_sha256);
    let runtime = payload.join(executable("bin/tradeassembly"));
    let state = root.join("state/local");
    let config_path = state.join("runtime.json");
    let fresh_configuration = !config_path.exists();
    if fresh_configuration && state.join("runtime.db").exists() {
        return Err("workspace_bootstrap_existing_database".into());
    }
    let authority = root.join(executable("authority/bin/warden"));
    let port = port.to_string();
    #[cfg(windows)]
    if config_path.exists() {
        let existing: Value = read_json(&config_path)?;
        if let Some(range) = existing.get("pluginSandboxWindowsProxyPortRange") {
            if range != &json!(windows_range.ok_or("windows_sandbox_port_range_missing")?) {
                return Err("windows_sandbox_port_range_changed".into());
            }
        }
    }
    #[cfg(not(windows))]
    let _ = windows_range;
    if config_path.exists() {
        // Frozen Core setup verifies its original bootstrap JSON byte-for-byte;
        // it is not a user-config migration API. Validate existing bindings and
        // update only the versioned sandbox path, leaving user settings intact.
        let mut prior = installed(root)?.unwrap_or(Installed {
            schema_version: 1,
            current: release.clone(),
            previous: None,
            warden_port: port.parse().map_err(|_| "warden_port_invalid")?,
        });
        let mut config: Value = read_json(&config_path)?;
        let sandbox = payload.join(executable("bin/tradeassembly-sandbox"));
        let next = Value::String(sandbox.to_str().ok_or("installation_path_invalid")?.into());
        // A retry may already have switched this binding before registration
        // failed. Only the verified prior or this staged release is admissible.
        if config["pluginSandboxCommand"] == next {
            prior.current = release.clone();
        }
        verify_prepared(root, &prior)?;
        if config["pluginSandboxCommand"] != next {
            config["pluginSandboxCommand"] = next;
            atomic_json(&config_path, &config)?;
        }
    } else {
        let mut setup = Command::new(&runtime);
        setup
            .args(["setup", "--state-dir"])
            .arg(&state)
            .arg("--warden-binary")
            .arg(&authority)
            .args(["--warden-port", &port]);
        let (success, result) = bounded_output(&mut setup)?;
        if !success {
            return Err("runtime_setup_failed_no_pointer_changed".into());
        }
        // Structured setup may include local identity details; don't print its stdout.
        if result.get("prepared").and_then(Value::as_bool) != Some(true)
            || result.get("automationReady").and_then(Value::as_bool) != Some(false)
        {
            return Err("runtime_setup_result_invalid".into());
        }
    }
    #[cfg(windows)]
    {
        let mut config: Value = read_json(&config_path)?;
        config["pluginSandboxWindowsProxyPortRange"] =
            json!(windows_range.ok_or("windows_sandbox_port_range_missing")?);
        atomic_json(&config_path, &config)?;
    }
    // Offline plugin registration is protected by real Warden. Run only the
    // freshly prepared, digest-bound local authority for this operation. It
    // does not evaluate a strategy and is always reaped, including on failure.
    let peps = prepare_peps(&runtime, &payload, &state)?;
    let port_number: u16 = port.parse().map_err(|_| "warden_port_invalid")?;
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port_number));
    let reservation = std::net::TcpListener::bind(address).map_err(|_| "warden_port_in_use")?;
    drop(reservation);
    let mut policy = OwnedPolicy(
        Command::new(&authority)
            .arg("--database")
            .arg(state.join("warden.sqlite"))
            .arg("--key-file")
            .arg(state.join("signing.seed"))
            .args(["--key-id", "tradeassembly-local-key"])
            .arg("--peps")
            .arg(peps)
            .args(["serve", "--bind", &address.to_string()])
            .arg("--token-file")
            .arg(state.join("warden.token"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "setup_policy_start_failed")?,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if policy
            .0
            .try_wait()
            .map_err(|_| "setup_policy_wait_failed")?
            .is_some()
        {
            return Err("setup_policy_exited".into());
        }
        if std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_millis(50))
            .is_ok()
        {
            break;
        }
        if std::time::Instant::now() >= deadline {
            return Err("setup_policy_ready_timeout".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let mut plugin = Command::new(runtime);
    plugin
        .arg("--config")
        .arg(state.join("runtime.json"))
        .args(["plugins", "install-default", "--offline"]);
    let (success, response) = bounded_output(&mut plugin)?;
    if !success || response.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("offline_plugin_install_failed_no_pointer_changed".into());
    }
    if fresh_configuration {
        crate::workspace_bootstrap::seal_fresh_install(
            root,
            serde_json::to_value(release).map_err(|_| "workspace_bootstrap_invalid")?,
            &response,
        )?;
    }
    Ok(())
}

pub fn install(package: &Path, root: &Path, upgrade: bool, port: u16) -> Result<Value> {
    let release: Release = read_json(&package.join("release.json"))?;
    release.validate_candidate()?;
    if release.target != host_target()? {
        return Err("package_host_target_mismatch".into());
    }
    if port == 0 {
        return Err("warden_port_invalid".into());
    }
    if digest(&package.join("bundle.tar.gz"))? != release.archive_sha256 {
        return Err("archive_digest_mismatch".into());
    }
    let root = root_path(root)?;
    let _lock = lock(&root, true)?;
    let current = installed(&root)?;
    if let Some(current) = &current {
        compatible_shape(&current.current, &release)?;
        if current.warden_port != port {
            return Err("warden_port_change_requires_migration".into());
        }
        if current.current != release && !upgrade {
            return Err("existing_installation_use_upgrade".into());
        }
    } else if root.join("state").exists() && !root.join("pending.json").exists() {
        return Err("unrecognized_existing_state".into());
    }
    if let Some(current) = &current {
        if current.current == release
            && (!root.join("pending.json").exists()
                || recover_committed_transition(&root, current)?)
        {
            verify_installed(&root, current)?;
            #[cfg(windows)]
            ensure_windows_srt(&root.join("versions").join(&release.archive_sha256), &root)?;
            return status(&root);
        }
    }
    if root.join("state/local").exists() {
        stopped(&root)?;
    }
    for dir in ["versions", "authority/bin", "state", "bin"] {
        private_dir(&root.join(dir))?;
    }
    let destination = root.join("versions").join(&release.archive_sha256);
    if !destination.exists() {
        let stage = tempfile::Builder::new()
            .prefix("stage-")
            .tempdir_in(root.join("versions"))
            .map_err(|_| "stage_create_failed")?;
        #[cfg(windows)]
        crate::windows_private::protect_empty_staging_directory(stage.path())
            .map_err(|_| "stage_create_failed")?;
        extract(&package.join("bundle.tar.gz"), stage.path())?;
        verify_bundle(stage.path(), &release)?;
        crate::candidate::verify(package, stage.path(), &release)?;
        #[cfg(not(windows))]
        fs::rename(stage.path(), &destination).map_err(|_| "payload_commit_failed")?;
        #[cfg(windows)]
        crate::windows_private::publish_directory(stage.path(), &destination)
            .map_err(|_| "payload_commit_failed")?;
    }
    verify_bundle(&destination, &release)?;
    crate::candidate::verify(package, &destination, &release)?;
    if let Some(current) = &current {
        compatible_payloads(&root, &current.current, &release)?;
    }
    // Native Windows SRT is machine-scoped. Provision once before any
    // installed pointer can make this version runnable. A cancelled UAC
    // prompt leaves an inert staged payload and can be retried explicitly.
    #[cfg(windows)]
    let windows_sandbox = ensure_windows_srt(&destination, &root)?;
    let authority = root.join(executable("authority/bin/warden"));
    if current.is_none() && !authority.exists() {
        #[cfg(not(windows))]
        fs::copy(destination.join(executable("bin/warden")), &authority)
            .map_err(|_| "authority_install_failed")?;
        #[cfg(windows)]
        crate::windows_private::copy_private(
            &destination.join(executable("bin/warden")),
            &authority,
            false,
        )
        .map_err(|_| "authority_install_failed")?;
    }
    let next = Installed {
        schema_version: 1,
        current: release.clone(),
        previous: current.as_ref().map(|s| s.current.clone()),
        warden_port: port,
    };
    pending_transition(&root, &next)?;
    if let Some(old) = &current {
        if old.current.warden_sha256 != release.warden_sha256 {
            transition_mac_authority(&root, &old.current, &release, port)?;
        }
    }
    if digest(&authority)? != release.warden_sha256 {
        return Err("installed_authority_changed".into());
    }
    #[cfg(windows)]
    let windows_range = Some(windows_sandbox.port_range);
    #[cfg(not(windows))]
    let windows_range = None;
    prepare(&root, &next.current, port, windows_range)?;
    // Stable launcher copied outside npm cache. It finds its installation from
    // its own executable location, not caller-controlled runtime configuration.
    let facade = root.join(executable("bin/tradeassembly"));
    let source = std::env::current_exe().map_err(|_| "installer_path_unavailable")?;
    #[cfg(not(windows))]
    {
        let temp = root.join(executable("bin/tradeassembly-next"));
        fs::copy(source, &temp).map_err(|_| "facade_install_failed")?;
        fs::rename(temp, facade).map_err(|_| "facade_install_failed")?;
    }
    #[cfg(windows)]
    crate::windows_private::copy_private(&source, &facade, true)
        .map_err(|_| "facade_install_failed")?;
    atomic_json(&root.join("installed.json"), &next)?;
    remove_pending(&root)?;
    #[cfg(not(windows))]
    return status(&root);
    #[cfg(windows)]
    {
        let mut result = status(&root)?;
        result["windowsSandboxProvisionedNow"] = json!(windows_sandbox.provisioned_now);
        result["windowsSandboxBehavioralReady"] = json!(true);
        result["windowsSandboxProxyPortRange"] = json!(windows_sandbox.port_range);
        Ok(result)
    }
}

fn verify_installed(root: &Path, record: &Installed) -> Result<()> {
    verify_bundle(
        &root.join("versions").join(&record.current.archive_sha256),
        &record.current,
    )?;
    if digest(&root.join(executable("authority/bin/warden")))? != record.current.warden_sha256 {
        return Err("installed_authority_changed".into());
    }
    verify_prepared(root, record)?;
    Ok(())
}

fn verify_prepared(root: &Path, record: &Installed) -> Result<()> {
    let state = root.join("state/local");
    let authority = root.join(executable("authority/bin/warden"));
    let local: Value = read_json(&state.join("installation.json"))?;
    if local["schemaVersion"] != "tradeassembly.local-installation.v1"
        || local["executable"] != authority.to_str().ok_or("installation_path_invalid")?
        || local["sha256"] != record.current.warden_sha256
        || local["port"] != record.warden_port
    {
        return Err("local_authority_binding_changed".into());
    }
    let config: Value = read_json(&state.join("runtime.json"))?;
    let sandbox = root
        .join("versions")
        .join(&record.current.archive_sha256)
        .join(executable("bin/tradeassembly-sandbox"));
    if config["databasePath"]
        != state
            .join("runtime.db")
            .to_str()
            .ok_or("installation_path_invalid")?
        || config["pluginSandboxCommand"] != sandbox.to_str().ok_or("installation_path_invalid")?
        || config["wardenSidecarUrl"] != format!("http://127.0.0.1:{}", record.warden_port)
        || config["wardenTokenRef"] != format!("file://{}", state.join("warden.token").display())
    {
        return Err("local_runtime_binding_changed".into());
    }
    for (name, length) in [("signing.seed", 32), ("warden.token", 64)] {
        let metadata = fs::symlink_metadata(state.join(name))
            .map_err(|_| "local_authority_material_unavailable")?;
        if !metadata.is_file() || metadata.len() != length {
            return Err("local_authority_material_invalid".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err("local_authority_material_insecure".into());
            }
        }
    }
    Ok(())
}

pub fn status(root: &Path) -> Result<Value> {
    let root = root
        .canonicalize()
        .map_err(|_| "installation_unavailable")?;
    let state = installed(&root)?.ok_or("installation_not_prepared")?;
    if root.join("pending.json").exists() {
        return Err("installation_transaction_pending_rerun_install".into());
    }
    verify_installed(&root, &state)?;
    Ok(
        json!({"schemaVersion":1,"installed":true,"version":state.current.version,"target":state.current.target,"payloadSha256":state.current.archive_sha256,"command":root.join(executable("bin/tradeassembly")),"stateDirectory":root.join("state/local"),"nextCommands":[{"command":root.join(executable("bin/tradeassembly")),"args":["policy","serve","--state-dir",root.join("state/local")]}],"mcp":{"command":root.join(executable("bin/tradeassembly")),"args":["--config",root.join("state/local/runtime.json"),"mcp","serve"]},"installationActivatedStrategy":false,"brokerConnectionStatus":"not_checked"}),
    )
}

/// Authenticate an exact existing stopped installation without invoking any of
/// its executable files or changing its receipt, configuration or data.
pub fn verify_stopped_installation(root: &Path, expected: &Release) -> Result<Value> {
    expected.validate()?;
    let canonical = root
        .canonicalize()
        .map_err(|_| "installation_unavailable")?;
    let record = installed(&canonical)?.ok_or("installation_not_prepared")?;
    if &record.current != expected {
        return Err("adoption_release_mismatch".into());
    }
    let receipt = status(&canonical)?;
    stopped(&canonical)?;
    Ok(receipt)
}

pub fn rollback(root: &Path) -> Result<Value> {
    let root = root_path(root)?;
    let _lock = lock(&root, true)?;
    let state = installed(&root)?.ok_or("installation_not_prepared")?;
    if recover_committed_transition(&root, &state)? {
        return status(&root);
    }
    let previous = state.previous.clone().ok_or("rollback_unavailable")?;
    compatible_payloads(&root, &state.current, &previous)?;
    stopped(&root)?;
    let next = Installed {
        schema_version: 1,
        current: previous,
        previous: Some(state.current.clone()),
        warden_port: state.warden_port,
    };
    if root.join("pending.json").exists() {
        let pending: Installed = read_json(&root.join("pending.json"))?;
        if pending != next {
            return Err("different_installation_transaction_pending".into());
        }
    }
    verify_bundle(
        &root.join("versions").join(&next.current.archive_sha256),
        &next.current,
    )?;
    pending_transition(&root, &next)?;
    if state.current.warden_sha256 != next.current.warden_sha256 {
        transition_mac_authority(&root, &state.current, &next.current, next.warden_port)?;
    }
    if digest(&root.join(executable("authority/bin/warden")))? != next.current.warden_sha256 {
        return Err("installed_authority_changed".into());
    }
    #[cfg(windows)]
    let windows_range = Some(
        ensure_windows_srt(
            &root.join("versions").join(&next.current.archive_sha256),
            &root,
        )?
        .port_range,
    );
    #[cfg(not(windows))]
    let windows_range = None;
    prepare(&root, &next.current, next.warden_port, windows_range)?;
    atomic_json(&root.join("installed.json"), &next)?;
    remove_pending(&root)?;
    status(&root)
}

fn remove_pending(root: &Path) -> Result<()> {
    #[cfg(windows)]
    return crate::windows_private::remove_durable(&root.join("pending.json"))
        .map_err(|_| "transaction_cleanup_failed".into());
    #[cfg(not(windows))]
    fs::remove_file(root.join("pending.json")).map_err(|_| "transaction_cleanup_failed".into())
}

pub fn run(root: &Path, args: &[String]) -> Result<i32> {
    let root = root
        .canonicalize()
        .map_err(|_| "installation_unavailable")?;
    let _lock = lock(&root, false)?;
    if root.join("pending.json").exists() {
        return Err("installation_transaction_pending_rerun_install".into());
    }
    let state = installed(&root)?.ok_or("installation_not_prepared")?;
    verify_prepared(&root, &state)?;
    // Validate the executable on every start, full inventory in status/install.
    let payload = root.join("versions").join(&state.current.archive_sha256);
    let bundle: Value = read_json(&payload.join("bundle.json"))?;
    if digest(&payload.join("bundle.json"))? != state.current.bundle_manifest_sha256 {
        return Err("bundle_manifest_digest_mismatch".into());
    }
    let runtime = payload.join(executable("bin/tradeassembly"));
    if digest(&runtime)?
        != bundle["files"][executable("bin/tradeassembly")]["sha256"]
            .as_str()
            .ok_or("runtime_digest_unavailable")?
    {
        return Err("runtime_digest_mismatch".into());
    }
    let status = Command::new(runtime)
        .args(args)
        .status()
        .map_err(|_| "runtime_launch_failed")?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    fn signature_image(signature: usize, marker: u8) -> Vec<u8> {
        let mut b = vec![0; 160 + signature];
        let len = b.len();
        for (offset, n) in [
            (0, 0xfeedfacfu32),
            (4, 0x0100000c),
            (12, 2),
            (16, 2),
            (20, 88),
            (32, 0x19),
            (36, 72),
            (104, 0x1d),
            (108, 16),
            (112, 160),
            (116, signature as u32),
        ] {
            b[offset..offset + 4].copy_from_slice(&n.to_le_bytes());
        }
        b[40..56].copy_from_slice(b"__LINKEDIT\0\0\0\0\0\0");
        b[64..72].copy_from_slice(&(len as u64).to_le_bytes());
        b[72..80].copy_from_slice(&120u64.to_le_bytes());
        b[80..88].copy_from_slice(&((len - 120) as u64).to_le_bytes());
        b[120..160].fill(42);
        b[160..164].copy_from_slice(&[0xfa, 0xde, 0x0c, 0xc0]);
        b[164..].fill(marker);
        b
    }
    fn authority_release(root: &Path, bytes: &[u8], archive: char) -> Release {
        let archive = archive.to_string().repeat(64);
        let payload = root.join("versions").join(&archive);
        fs::create_dir_all(payload.join("bin")).unwrap();
        let mut files = serde_json::Map::new();
        for name in [
            "bin/tradeassembly",
            "bin/warden",
            "bin/tradeassembly-sandbox",
        ] {
            let p = payload.join(name);
            fs::write(&p, bytes).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
            }
            files.insert(name.into(), json!({"sha256":digest(&p).unwrap()}));
        }
        atomic_json(
            &payload.join("bundle.json"),
            &json!({"target":"aarch64-apple-darwin","files":files}),
        )
        .unwrap();
        Release {
            schema_version: 1,
            version: "0.2.1-beta.1".into(),
            target: "aarch64-apple-darwin".into(),
            parent_lock_sha256: crate::PARENT_SHA.into(),
            bundle_manifest_sha256: digest(&payload.join("bundle.json")).unwrap(),
            archive_sha256: archive,
            warden_sha256: digest(&payload.join("bin/warden")).unwrap(),
            state_compatibility: "f2-local-v1".into(),
            candidate_descriptor_sha256: None,
            deployment_environment: None,
            connection_profile_sha256: None,
        }
    }
    #[test]
    fn signature_only_authority_compatibility_binds_both_payloads_and_supports_rollback() {
        let root = tempfile::tempdir().unwrap();
        let old = authority_release(root.path(), &signature_image(32, 1), 'a');
        let new = authority_release(root.path(), &signature_image(64, 2), 'b');
        assert!(compatible(&old, &new).is_err());
        compatible_payloads(root.path(), &old, &new).unwrap();
        compatible_payloads(root.path(), &new, &old).unwrap();
        let mut changed = signature_image(64, 2);
        changed[130] ^= 1;
        let bad = authority_release(root.path(), &changed, 'c');
        assert!(compatible_payloads(root.path(), &old, &bad).is_err());
        let mut wrong = new.clone();
        wrong.state_compatibility = "unknown".into();
        assert!(compatible_payloads(root.path(), &old, &wrong).is_err());
        let p = root
            .path()
            .join("versions")
            .join(&new.archive_sha256)
            .join("bin/warden");
        fs::write(&p, signature_image(32, 1)).unwrap();
        assert!(compatible_payloads(root.path(), &old, &new).is_err());
        assert!(!root.path().join("pending.json").exists());
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn signature_authority_transaction_recovers_mixed_bindings_without_changing_secret_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let old = authority_release(root, &signature_image(32, 1), 'a');
        let new = authority_release(root, &signature_image(64, 2), 'b');
        private_dir(&root.join("authority/bin")).unwrap();
        private_dir(&root.join("state/local")).unwrap();
        let authority = root.join("authority/bin/warden");
        fs::write(&authority, signature_image(32, 1)).unwrap();
        let state = root.join("state/local");
        for (name, bytes) in [
            ("signing.seed", vec![7u8; 32]),
            ("warden.token", vec![8u8; 64]),
        ] {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(state.join(name))
                .unwrap();
            f.write_all(&bytes).unwrap();
        }
        atomic_json(&state.join("installation.json"),&json!({"schemaVersion":"tradeassembly.local-installation.v1","executable":authority,"sha256":old.warden_sha256,"port":8181,"retained":"same"})).unwrap();
        atomic_json(&state.join("runtime.json"),&json!({"databasePath":state.join("runtime.db"),"pluginSandboxCommand":root.join("versions").join(&old.archive_sha256).join("bin/tradeassembly-sandbox"),"wardenSidecarUrl":"http://127.0.0.1:8181","wardenTokenRef":format!("file://{}",state.join("warden.token").display()),"retained":"same"})).unwrap();
        let next = Installed {
            schema_version: 1,
            current: new.clone(),
            previous: Some(old.clone()),
            warden_port: 8181,
        };
        stopped(root).unwrap();
        pending_transition(root, &next).unwrap();
        // Simulated crash after the atomic binary replacement, before local metadata.
        fs::write(&authority, signature_image(64, 2)).unwrap();
        transition_mac_authority(root, &old, &new, 8181).unwrap();
        transition_mac_authority(root, &old, &new, 8181).unwrap();
        verify_prepared(root, &next).unwrap();
        assert_eq!(fs::read(state.join("signing.seed")).unwrap(), vec![7u8; 32]);
        assert_eq!(fs::read(state.join("warden.token")).unwrap(), vec![8u8; 64]);
        assert_eq!(
            read_json::<Value>(&state.join("runtime.json")).unwrap()["retained"],
            "same"
        );
        assert_eq!(
            read_json::<Value>(&state.join("installation.json")).unwrap()["retained"],
            "same"
        );
        let reverse = Installed {
            schema_version: 1,
            current: old.clone(),
            previous: Some(new.clone()),
            warden_port: 8181,
        };
        atomic_json(&root.join("pending.json"), &reverse).unwrap();
        stopped(root).unwrap();
        transition_mac_authority(root, &new, &old, 8181).unwrap();
        verify_prepared(root, &reverse).unwrap();
    }
    use super::*;
    #[test]
    fn f2_mac_authority_transition_is_exact_pair_only() {
        let mut old = Release {
            schema_version: 1,
            version: "0.1.0-beta.1".into(),
            target: "aarch64-apple-darwin".into(),
            parent_lock_sha256: crate::PARENT_SHA.into(),
            bundle_manifest_sha256: crate::FROZEN_MAC_SHA.into(),
            archive_sha256: "a".repeat(64),
            warden_sha256: F2_MAC_BASELINE_WARDEN.into(),
            state_compatibility: "f2-local-v1".into(),
            candidate_descriptor_sha256: None,
            deployment_environment: None,
            connection_profile_sha256: None,
        };
        let mut new = old.clone();
        new.schema_version = 2;
        new.version = "0.1.0-beta.3".into();
        new.warden_sha256 = F2_MAC_GITHUB_WARDEN.into();
        assert!(compatible(&old, &new).is_ok());
        assert!(compatible(&new, &old).is_ok());
        let baseline_warden = old.warden_sha256.clone();
        old.warden_sha256 = F2_MAC_PUBLIC_WARDEN.into();
        new.warden_sha256 = F2_MAC_SECURITY_CANDIDATE_WARDEN.into();
        assert!(compatible(&old, &new).is_ok());
        assert!(compatible(&new, &old).is_ok());
        assert!(compatible(
            &old,
            &Release {
                warden_sha256: baseline_warden.clone(),
                ..new.clone()
            }
        )
        .is_err());
        old.warden_sha256 = baseline_warden;
        new.warden_sha256 = "b".repeat(64);
        assert!(compatible(&old, &new).is_err());
        new.warden_sha256 = F2_MAC_GITHUB_WARDEN.into();
        old.target = "x86_64-unknown-linux-gnu".into();
        new.target = old.target.clone();
        assert!(compatible(&old, &new).is_err());
        old.target = "aarch64-apple-darwin".into();
        new.target = old.target.clone();
        new.state_compatibility = "unqualified".into();
        assert!(compatible(&old, &new).is_err());
    }

    #[test]
    fn pending_authority_transition_rejects_another_target() {
        let root = tempfile::tempdir().unwrap();
        let release = Release {
            schema_version: 1,
            version: "0.1.0-beta.1".into(),
            target: "aarch64-apple-darwin".into(),
            parent_lock_sha256: crate::PARENT_SHA.into(),
            bundle_manifest_sha256: crate::FROZEN_MAC_SHA.into(),
            archive_sha256: "a".repeat(64),
            warden_sha256: F2_MAC_BASELINE_WARDEN.into(),
            state_compatibility: "f2-local-v1".into(),
            candidate_descriptor_sha256: None,
            deployment_environment: None,
            connection_profile_sha256: None,
        };
        let mut pending = Installed {
            schema_version: 1,
            current: release,
            previous: None,
            warden_port: 8181,
        };
        pending_transition(root.path(), &pending).unwrap();
        pending_transition(root.path(), &pending).unwrap();
        pending.warden_port = 8182;
        assert_eq!(
            pending_transition(root.path(), &pending).unwrap_err(),
            "different_installation_transaction_pending"
        );
    }
    #[test]
    fn windows_srt_setup_is_one_time_and_partial_state_fails_closed() {
        let status = |exists, credential, wfp| json!({"user":{"user":{"exists":exists},"cred_present":credential},"wfp":{"state":wfp}});
        assert!(windows_srt_install_needed(&status(false, false, "absent")).unwrap());
        assert!(windows_srt_install_needed(&status(false, false, "cannot-read")).unwrap());
        for wfp in ["installed", "cannot-read"] {
            assert!(!windows_srt_install_needed(&status(true, true, wfp)).unwrap());
        }
        for partial in [
            status(true, false, "installed"),
            status(true, true, "absent"),
            status(false, true, "absent"),
            status(false, false, "installed"),
        ] {
            assert!(windows_srt_install_needed(&partial).is_err());
        }
        assert!(windows_srt_install_needed(&json!({})).is_err());
    }
    #[test]
    fn windows_srt_range_requires_a_bounded_observed_binding() {
        assert_eq!(
            windows_srt_port_range(&json!({"wfp":{"port_range":[40080,40089]}})).unwrap(),
            Some([40080, 40089])
        );
        assert_eq!(windows_srt_port_range(&json!({"wfp":{}})).unwrap(), None);
        for invalid in [
            json!([0, 9]),
            json!([40089, 40080]),
            json!([40080, 40180]),
            json!([40080]),
            json!([40080, 70000]),
        ] {
            assert!(windows_srt_port_range(&json!({"wfp":{"port_range":invalid}})).is_err());
        }
    }
    #[test]
    fn windows_srt_retry_range_record_is_stable_and_rejects_config_drift() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("windows-srt.json"),
            r#"{"schemaVersion":1,"portRange":[40080,40089]}"#,
        )
        .unwrap();
        assert_eq!(
            stored_windows_srt_port_range(root.path()).unwrap(),
            Some([40080, 40089])
        );
        fs::create_dir_all(root.path().join("state/local")).unwrap();
        fs::write(
            root.path().join("state/local/runtime.json"),
            r#"{"pluginSandboxWindowsProxyPortRange":[60080,60089]}"#,
        )
        .unwrap();
        assert_eq!(
            stored_windows_srt_port_range(root.path()).unwrap_err(),
            "windows_sandbox_port_range_changed"
        );
    }
    #[test]
    fn actual_sqlite_state_blocks_active_execution_and_lease() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("runtime.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE tradeassembly_kv(namespace TEXT,value_json TEXT); CREATE TABLE runtime_leases(expires_at_ms INTEGER);").unwrap();
        assert!(stopped_database(&path, 100).is_ok());
        db.execute(
            "INSERT INTO tradeassembly_kv VALUES('agent_deployments',?1)",
            [r#"{"deployment":{"desiredState":"active"}}"#],
        )
        .unwrap();
        assert_eq!(
            stopped_database(&path, 100).unwrap_err(),
            "rig_has_active_or_unknown_execution_state"
        );
        db.execute(
            "UPDATE tradeassembly_kv SET value_json=?1",
            [r#"{"deployment":{"desiredState":"paused"}}"#],
        )
        .unwrap();
        assert!(stopped_database(&path, 100).is_ok());
        db.execute("INSERT INTO runtime_leases VALUES(101)", [])
            .unwrap();
        assert_eq!(
            stopped_database(&path, 100).unwrap_err(),
            "rig_has_unexpired_lease"
        );
        assert!(stopped_database(&path, 102).is_ok());
        db.execute("UPDATE tradeassembly_kv SET value_json='{}'", [])
            .unwrap();
        assert_eq!(
            stopped_database(&path, 102).unwrap_err(),
            "state_record_unknown"
        );
    }
    #[test]
    fn concurrent_facade_prevents_upgrade_lock() {
        let temp = tempfile::tempdir().unwrap();
        let running = lock(temp.path(), false).unwrap();
        assert!(lock(temp.path(), true).is_err());
        drop(running);
        assert!(lock(temp.path(), true).is_ok());
    }
}
