//! Account-free, foreground local Warden installation.
//!
//! This module deliberately does not supervise a process. It prepares private
//! state and returns the exact command the caller may execute in the foreground.

mod compatibility;
mod update;

use crate::finance_authority::{
    REQUIRED_WARDEN_SERVICE_VERSION, TRADEASSEMBLY_PEP_MANIFEST, TRADEASSEMBLY_POLICY_BUNDLE,
};
use crate::local_owner_identity::LocalOwnerIdentity;
use crate::runtime_config::RuntimeConfigLayer;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
#[cfg(not(windows))]
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
#[cfg(not(windows))]
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const KEY_ID: &str = "tradeassembly-local-key";
const SCHEMA: &str = "tradeassembly.local-installation.v1";
const SETUP_SCHEMA: &str = "tradeassembly.local-setup.v1";
const TIMEOUT: Duration = Duration::from_secs(30);
// Approved pre-versioned Studio and Core candidate pairs. Match the complete
// pair so a partial or edited installation cannot enter the migration lane.
const LEGACY_POLICY_PAIRS: [(&str, &str); 3] = [
    (
        "ac599c47b59424fb547b4377c1bf6ac80f9d405739d1931c1f8faba7718b7f27",
        "2acf8cbf90ef7540f5aa4210322dcfd66bc36e91341864f8342e3f56c2be9cc5",
    ),
    (
        "10c3440ed6211bd9543daf73191b9f685c530b2d4d9f4cfbd13ddab0dde70be9",
        "a8035e1480cf4008e5cd71d136efedb0e6c140a59e3c3340c42a88a11ae86dd8",
    ),
    (
        "e0232bc01e6d19757f4ffaed9294a26ac46de4650e7d021e9e92d8287b53a863",
        "a8035e1480cf4008e5cd71d136efedb0e6c140a59e3c3340c42a88a11ae86dd8",
    ),
];

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Installation {
    schema_version: String,
    service_version: String,
    executable: String,
    sha256: String,
    port: u16,
}

/// Prepare a private local installation and return non-secret setup metadata.
pub fn prepare(state_dir: &Path, warden_binary: &Path, port: u16) -> Result<Value, String> {
    if port == 0 {
        return Err("local_install_port_invalid".into());
    }
    let state = prepare_state_root(state_dir)?;
    let binary = absolute_binary(warden_binary)?;
    if !binary.is_file() {
        return Err("local_install_binary_unavailable".into());
    }

    let installation_path = state.join("installation.json");
    let digest = sha256_file(&binary)?;
    let mut relocated = false;
    let installation = if installation_path.exists() {
        let saved = read_installation(&installation_path)?;
        if saved.schema_version != SCHEMA
            || saved.service_version != REQUIRED_WARDEN_SERVICE_VERSION
            || saved.port != port
        {
            return Err("local_installation_integrity_failed".into());
        }
        relocated = saved.executable != binary.display().to_string();
        update::verify(&state, &saved, &binary, &digest)?;
        saved
    } else {
        for entry in fs::read_dir(&state).map_err(|_| "local_install_state_unavailable")? {
            let entry = entry.map_err(|_| "local_install_state_unavailable")?;
            if !recoverable_staging_name(entry.file_name().to_string_lossy().as_ref()) {
                return Err("local_install_state_unrecognized".into());
            }
        }
        verify_version(&binary)?;
        Installation {
            schema_version: SCHEMA.into(),
            service_version: REQUIRED_WARDEN_SERVICE_VERSION.into(),
            executable: binary.display().to_string(),
            sha256: digest,
            port,
        }
    };
    // Bind partial work before generating keys. A retry must not adopt an
    // unrelated directory merely because it contains similarly named files.
    publish_json(&installation_path, &installation)?;
    let executable = std::env::current_exe().map_err(|_| "local_install_executable_unavailable")?;
    let policy_arguments = if cfg!(target_os = "macos") {
        vec![
            "policy".to_string(),
            "launchd".into(),
            "install".into(),
            "--state-dir".into(),
            absolute(&state)?.display().to_string(),
        ]
    } else {
        vec![
            "policy".to_string(),
            "serve".into(),
            "--state-dir".into(),
            absolute(&state)?.display().to_string(),
        ]
    };

    let database = state.join("runtime.db");
    let auth = state.join("auth");
    let warden_database = state.join("warden.sqlite");
    let key = state.join("signing.seed");
    let token = state.join("warden.token");
    let runtime = state.join("runtime.json");
    let (policy, peps) = policy_files(&state, true)?;
    private_bytes(&key, 32)?;
    private_token(&token)?;

    let mut bootstrap = base_command(&binary, &warden_database, &key, &peps);
    if warden_database.is_file() {
        run_bounded(&mut bootstrap, &[OsString::from("receipt-keys")])?;
    } else {
        run_bounded(&mut bootstrap, &[OsString::from("bootstrap")])?;
    }
    install_policy(&binary, &warden_database, &key, &policy, &peps)?;

    let owner = LocalOwnerIdentity::for_database(&database)?;
    let config = RuntimeConfigLayer {
        profile: Some("local".into()),
        database_path: Some(absolute(&database)?.display().to_string()),
        artifact_root: Some(absolute(&state.join("artifacts"))?.display().to_string()),
        oidc_profile: Some("local_owner".into()),
        // Keep the optional hosted-session binding installation-scoped. The
        // packaged connection profile derives a Bitwarden item name from this
        // path; a relative default would make the same installation appear as
        // a different user session when an MCP host changes its working
        // directory.
        oidc_session_path: Some(
            absolute(&auth.join("cli-session.bin"))?
                .display()
                .to_string(),
        ),
        oidc_session_key_path: Some(
            absolute(&auth.join("cli-session.key"))?
                .display()
                .to_string(),
        ),
        legal_receipt_root: Some(
            absolute(&state.join("legal/receipts"))?
                .display()
                .to_string(),
        ),
        legal_trusted_keys_path: Some(
            absolute(&state.join("legal/trusted-keys.json"))?
                .display()
                .to_string(),
        ),
        legal_policy_path: Some(
            absolute(&state.join("legal/policy.json"))?
                .display()
                .to_string(),
        ),
        warden_sidecar_url: Some(format!("http://127.0.0.1:{port}")),
        warden_token_ref: Some(format!("file://{}", absolute(&token)?.display())),
        warden_required_version: Some(REQUIRED_WARDEN_SERVICE_VERSION.into()),
        plugin_sandbox_command: bundled_sandbox_command(),
        ..RuntimeConfigLayer::default()
    };
    publish_or_relocate_runtime_config(&runtime, &config, relocated)?;
    publish_json(&installation_path, &installation)?;

    Ok(json!({
        "ok": true,
        "schemaVersion": SETUP_SCHEMA,
        "prepared": true,
        "policyRunning": false,
        "automationReady": false,
        "sandboxConfigured": config.plugin_sandbox_command.is_some(),
        "runtimeConfigPath": absolute(&runtime)?.display().to_string(),
        "installationPath": absolute(&installation_path)?.display().to_string(),
        "ownerId": owner.stable_identity_id,
        "port": port,
        "nextCommands": [
            {"command":executable, "arguments":policy_arguments},
            {"command":executable, "arguments":["--config", absolute(&runtime)?.display().to_string(), "mcp", "serve"]}
        ],
        "message":"Local policy state is prepared. Run the policy service and attach MCP. Broker and agent setup are separate; no strategy was created or activated.",
    }))
}

fn bundled_sandbox_command() -> Option<String> {
    let executable = std::env::current_exe().ok()?;
    let bin = executable.parent()?;
    let root = bin.parent()?;
    if bin.file_name()? != "bin" || !root.join("bundle.json").is_file() {
        return None;
    }
    let launcher = bin.join(if cfg!(windows) {
        "tradeassembly-sandbox.exe"
    } else {
        "tradeassembly-sandbox"
    });
    if !launcher.is_file() {
        return None;
    }
    Some(launcher.display().to_string())
}

fn install_policy(
    binary: &Path,
    database: &Path,
    key: &Path,
    policy: &Path,
    peps: &Path,
) -> Result<(), String> {
    let mut command = base_command(binary, database, key, peps);
    run_bounded(
        &mut command,
        &[
            OsString::from("install-policy"),
            OsString::from("--bundle"),
            policy.as_os_str().to_owned(),
        ],
    )?;
    Ok(())
}

fn verified_policy_installation(
    state: &Path,
    candidate_binary: Option<&Path>,
) -> Result<(Installation, PathBuf), String> {
    let installation = read_installation(&state.join("installation.json"))?;
    if installation.schema_version != SCHEMA
        || installation.service_version != REQUIRED_WARDEN_SERVICE_VERSION
        || installation.port == 0
    {
        return Err("local_installation_record_invalid".into());
    }
    let binary = match candidate_binary {
        Some(path) => absolute_binary(path)?,
        None => {
            let path = PathBuf::from(&installation.executable);
            if !path.is_absolute() {
                return Err("local_installation_integrity_failed".into());
            }
            path
        }
    };
    update::verify(state, &installation, &binary, &sha256_file(&binary)?)?;
    let database = state.join("warden.sqlite");
    reject_symlinks(&database)?;
    let key = state.join("signing.seed");
    if !key.is_file() || !state.join("warden.token").is_file() {
        return Err("local_installation_incomplete".into());
    }
    validate_private_file(&key, 32)?;
    validate_private_file(&state.join("warden.token"), 64)?;
    Ok((installation, binary))
}

/// Admit an authenticated compatible replacement without changing enrollment.
/// The caller owns artifact authentication and stopping the existing service.
pub fn authorize_update(
    state_dir: &Path,
    binary: &Path,
    port: u16,
    enrolled: &str,
    candidate: &str,
) -> Result<(), String> {
    update::admit(state_dir, binary, port, enrolled, candidate)
}

/// Stage this runtime's policy without rewriting runtime configuration.
pub fn prepare_existing_policy(state_dir: &Path) -> Result<Value, String> {
    let state = validate_state_root(state_dir)?;
    let (installation, binary) = verified_policy_installation(&state, None)?;
    let _reservation = std::net::TcpListener::bind(("127.0.0.1", installation.port))
        .map_err(|_| "local_policy_port_in_use")?;
    let database = state.join("warden.sqlite");
    if !database.is_file() {
        return Err("local_installation_incomplete".into());
    }
    let (policy, peps) = policy_files(&state, true)?;
    let key = state.join("signing.seed");
    install_policy(&binary, &database, &key, &policy, &peps)?;
    let relative_peps = peps
        .strip_prefix(&state)
        .map_err(|_| "local_install_state_invalid")?;
    Ok(json!({
        "ok": true,
        "schemaVersion": "tradeassembly.local-policy-prepare.v1",
        "pepsPath": relative_peps.to_str().ok_or("local_install_state_invalid")?.replace('\\', "/"),
    }))
}

/// Build the foreground Warden command after validating the persisted install.
pub fn policy_command(state_dir: &Path) -> Result<Command, String> {
    policy_command_for(state_dir, None)
}

/// Build the foreground Warden command for either the enrolled executable or
/// an explicitly admitted relocated executable.
pub fn policy_command_for(
    state_dir: &Path,
    warden_binary: Option<&Path>,
) -> Result<Command, String> {
    let state = validate_state_root(state_dir)?;
    let (installation, binary) = verified_policy_installation(&state, warden_binary)?;
    let (_, peps) = policy_files(&state, false)?;
    let mut command = base_command(
        &binary,
        &state.join("warden.sqlite"),
        &state.join("signing.seed"),
        &peps,
    );
    command
        .arg("serve")
        .arg("--bind")
        .arg(format!("127.0.0.1:{}", installation.port))
        .arg("--token-file")
        .arg(absolute(&state.join("warden.token"))?);
    Ok(command)
}

fn policy_files(state: &Path, prepare: bool) -> Result<(PathBuf, PathBuf), String> {
    let legacy_policy = state.join("policy-bundle.json");
    let legacy_peps = state.join("peps.json");
    let current_policy = hex_encode(&Sha256::digest(TRADEASSEMBLY_POLICY_BUNDLE));
    let current_peps = hex_encode(&Sha256::digest(TRADEASSEMBLY_PEP_MANIFEST));
    let saved_policy = policy_file_hash(&legacy_policy)?;
    let saved_peps = policy_file_hash(&legacy_peps)?;
    let (policy, peps) = if saved_policy
        .as_ref()
        .is_none_or(|hash| hash == &current_policy)
        && saved_peps.as_ref().is_none_or(|hash| hash == &current_peps)
    {
        (legacy_policy, legacy_peps)
    } else if saved_policy
        .as_deref()
        .zip(saved_peps.as_deref())
        .is_some_and(|pair| LEGACY_POLICY_PAIRS.contains(&pair))
    {
        // Keep the old entry points usable by the previous app. No runtime
        // uses the preserved policy files with the newly compiled policy.
        let legal = state.join("legal");
        let versions = legal.join("warden-policies");
        let selected = versions.join(format!("{current_policy}-{current_peps}"));
        for directory in [&legal, &versions, &selected] {
            reject_symlinks(directory)?;
            if prepare {
                create_private_directory(directory)?;
            }
            validate_state_root(directory)?;
        }
        (
            selected.join("policy-bundle.json"),
            selected.join("peps.json"),
        )
    } else {
        return Err("local_install_policy_integrity_failed".into());
    };
    for (path, text, hash) in [
        (&policy, TRADEASSEMBLY_POLICY_BUNDLE, &current_policy),
        (&peps, TRADEASSEMBLY_PEP_MANIFEST, &current_peps),
    ] {
        if prepare {
            publish_or_verify_text(path, text)?;
        } else if policy_file_hash(path)?.as_deref() != Some(hash.as_str()) {
            return Err("local_install_policy_integrity_failed".into());
        }
    }
    Ok((policy, peps))
}

fn policy_file_hash(path: &Path) -> Result<Option<String>, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("local_install_policy_integrity_failed".into()),
    };
    if metadata.len() > 1024 * 1024 {
        return Err("local_install_policy_integrity_failed".into());
    }
    validate_private_file(path, metadata.len())?;
    let bytes = read_private_bytes(path).map_err(|_| "local_install_policy_integrity_failed")?;
    Ok(Some(hex_encode(&Sha256::digest(bytes))))
}

fn create_private_directory(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    crate::windows_private::ensure_directory(path).map_err(|_| "local_install_state_insecure")?;
    #[cfg(not(windows))]
    {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return Err("local_install_state_unavailable".into()),
        }
    }
    Ok(())
}

fn base_command(binary: &Path, database: &Path, key: &Path, peps: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .arg("--database")
        .arg(database)
        .arg("--key-file")
        .arg(key)
        .arg("--key-id")
        .arg(KEY_ID)
        .arg("--peps")
        .arg(peps)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn run_bounded(command: &mut Command, args: &[OsString]) -> Result<(), String> {
    run_bounded_for(command, args, TIMEOUT)
}

fn run_bounded_for(
    command: &mut Command,
    args: &[OsString],
    timeout: Duration,
) -> Result<(), String> {
    let mut child = command
        .args(args)
        .spawn()
        .map_err(|_| "local_install_command_failed")?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err("local_install_command_failed".into()),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("local_install_command_timeout".into());
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("local_install_command_failed".into());
            }
        }
    }
}

fn verify_version(binary: &Path) -> Result<(), String> {
    let mut command = Command::new(binary);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|_| "local_install_binary_incompatible")?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let output = child
                    .stdout
                    .take()
                    .and_then(|mut stream| {
                        let mut bytes = Vec::new();
                        std::io::Read::read_to_end(&mut stream, &mut bytes).ok()?;
                        Some(bytes)
                    })
                    .ok_or("local_install_binary_incompatible")?;
                if String::from_utf8(output).ok().is_some_and(|text| {
                    text.trim() == format!("warden {}", REQUIRED_WARDEN_SERVICE_VERSION)
                }) {
                    return Ok(());
                }
                return Err("local_install_binary_incompatible".into());
            }
            Ok(Some(_)) => return Err("local_install_binary_incompatible".into()),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("local_install_binary_incompatible".into());
            }
        }
    }
}

fn prepare_state_root(path: &Path) -> Result<PathBuf, String> {
    let path = system_state_path(path);
    if !path.is_absolute() {
        return Err("local_install_state_must_be_absolute".into());
    }
    reject_symlinks(&path)?;
    #[cfg(windows)]
    crate::windows_private::ensure_directory(&path).map_err(|_| "local_install_state_insecure")?;
    #[cfg(not(windows))]
    if !path.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&path)
            .map_err(|_| "local_install_state_unavailable")?;
    }
    let state = validate_state_root(&path)?;
    for entry in fs::read_dir(&state).map_err(|_| "local_install_state_unavailable")? {
        let entry = entry.map_err(|_| "local_install_state_unavailable")?;
        let name = entry.file_name();
        #[cfg(windows)]
        if recoverable_staging_name(name.to_string_lossy().as_ref()) {
            // A crashed atomic publication may leave private scratch bytes.
            // Preserve them; never adopt their content or unlink an active
            // writer's file. The real handle still must pass owner/DACL and
            // reparse checks before this exception permits retrying setup.
            drop(
                crate::windows_private::open_read(&entry.path())
                    .map_err(|_| "local_install_state_insecure")?,
            );
            continue;
        }
        if entry
            .file_type()
            .map_err(|_| "local_install_state_unavailable")?
            .is_symlink()
        {
            return Err("local_install_state_symlink".into());
        }
        if name == "credentials" || name == "auth" {
            // Existing provider custody and installation-scoped agent sign-in
            // stay in place through setup. Their owners validate the contents.
            validate_state_root(&entry.path())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if symlink_metadata(&entry.path())?.uid() != unsafe { libc::geteuid() } {
                    return Err("local_install_state_insecure".into());
                }
            }
        }
        if !recognized(name.to_string_lossy().as_ref()) {
            return Err("local_install_state_unrecognized".into());
        }
    }
    Ok(state)
}

fn validate_state_root(path: &Path) -> Result<PathBuf, String> {
    let path = system_state_path(path);
    if !path.is_absolute() || symlink_metadata(&path)?.file_type().is_symlink() {
        return Err("local_install_state_invalid".into());
    }
    let meta = symlink_metadata(&path)?;
    if !meta.is_dir() {
        return Err("local_install_state_invalid".into());
    }
    #[cfg(windows)]
    crate::windows_private::validate_directory(&path)
        .map_err(|_| "local_install_state_insecure")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("local_install_state_insecure".into());
        }
    }
    reject_symlinks(&path)?;
    Ok(path)
}

// macOS exposes /tmp as the OS-owned /private/tmp symlink. Normalize only
// that fixed platform alias before applying the no-user-controlled-symlink
// rule. All other path components are still checked with lstat below.
fn system_state_path(path: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(suffix) = path.strip_prefix("/tmp") {
            return Path::new("/private/tmp").join(suffix);
        }
    }
    path.to_path_buf()
}

fn recognized(name: &str) -> bool {
    matches!(
        name,
        "installation.json"
            | "runtime.json"
            | "runtime.db"
            | "warden.sqlite"
            | "warden.sqlite-shm"
            | "warden.sqlite-wal"
            | "warden.sqlite.integrity-witness"
            | "warden.sqlite.integrity-key"
            | "warden.sqlite.integrity-lock"
            | "warden.sqlite.integrity-anchor"
            | "warden.sqlite.integrity-pending"
            | "runtime.db-shm"
            | "runtime.db-wal"
            | "runtime.db.oauth.lock"
            | "runtime.db.onboarding.lock"
            | "signing.seed"
            | "warden.token"
            | "policy-bundle.json"
            | "peps.json"
            | "policy.stdout.log"
            | "policy.stderr.log"
            | "agent-runner.out.log"
            | "agent-runner.err.log"
            | "artifacts"
            | "credentials"
            | "auth"
            | "legal"
            | ".local-owner"
            | "runtime.db.local-owner"
    )
}

fn recoverable_staging_name(name: &str) -> bool {
    cfg!(windows) && private_staging_name(name)
}

fn private_staging_name(name: &str) -> bool {
    name.strip_prefix(".tradeassembly-local-write-")
        .and_then(|name| name.strip_suffix(".tmp"))
        .is_some_and(|nonce| {
            nonce.len() == 32
                && nonce
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

fn reject_symlinks(path: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => current.push(component),
            Component::CurDir => {}
            Component::ParentDir => return Err("local_install_state_invalid".into()),
            Component::Normal(_) => {
                current.push(component);
                if fs::symlink_metadata(&current)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    return Err("local_install_state_symlink".into());
                }
            }
        }
    }
    Ok(())
}

fn validate_private_file(path: &Path, size: u64) -> Result<(), String> {
    #[cfg(windows)]
    {
        let file =
            crate::windows_private::open_read(path).map_err(|_| "local_install_secret_insecure")?;
        if file
            .metadata()
            .map_err(|_| "local_install_secret_invalid")?
            .len()
            != size
        {
            return Err("local_install_secret_invalid".into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let metadata = fs::symlink_metadata(path).map_err(|_| "local_install_secret_invalid")?;
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() != size {
            return Err("local_install_secret_invalid".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err("local_install_secret_insecure".into());
            }
        }
        Ok(())
    }
}

fn private_bytes(path: &Path, size: usize) -> Result<(), String> {
    if path.exists() {
        validate_private_file(path, size as u64)?;
        return Ok(());
    }
    let mut bytes = vec![0_u8; size];
    OsRng.fill_bytes(&mut bytes);
    publish_bytes(path, &bytes)
}

fn private_token(path: &Path) -> Result<(), String> {
    if path.exists() {
        validate_private_file(path, 64)?;
        let bytes = read_private_bytes(path).map_err(|_| "local_install_secret_invalid")?;
        if bytes.len() != 64 || !bytes.iter().all(|b| b.is_ascii_hexdigit()) {
            return Err("local_install_secret_invalid".into());
        }
        return Ok(());
    }
    let mut bytes = [0_u8; 32];
    OsRng.fill_bytes(&mut bytes);
    publish_bytes(path, hex_encode(&bytes).as_bytes())
}

fn publish_or_verify_text(path: &Path, text: &str) -> Result<(), String> {
    if path.exists() {
        validate_private_file(path, text.len() as u64)?;
        if read_private_bytes(path).map_err(|_| "local_install_state_invalid")? != text.as_bytes() {
            return Err("local_install_policy_integrity_failed".into());
        }
        return Ok(());
    }
    publish_bytes(path, text.as_bytes())
}

fn publish_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| "local_install_state_write_failed")?;
    if path.exists() {
        validate_private_file(path, bytes.len() as u64)?;
        if read_private_bytes(path).map_err(|_| "local_install_state_invalid")? != bytes {
            return Err("local_install_state_integrity_failed".into());
        }
        return Ok(());
    }
    publish_bytes(path, &bytes)
}

fn publish_or_relocate_runtime_config(
    path: &Path,
    config: &RuntimeConfigLayer,
    relocated: bool,
) -> Result<(), String> {
    if !relocated || !path.exists() {
        return publish_json(path, config);
    }
    let bytes = serde_json::to_vec_pretty(config).map_err(|_| "local_install_encode_failed")?;
    let meta = symlink_metadata(path)?;
    if meta.len() > 65_536 {
        return Err("local_install_state_integrity_failed".into());
    }
    validate_private_file(path, meta.len())?;
    let existing_bytes =
        read_private_bytes(path).map_err(|_| "local_install_state_write_failed")?;
    if existing_bytes == bytes {
        return Ok(());
    }
    let mut existing: Value = serde_json::from_slice(&existing_bytes)
        .map_err(|_| "local_install_state_integrity_failed")?;
    let mut desired: Value =
        serde_json::from_slice(&bytes).map_err(|_| "local_install_state_integrity_failed")?;
    if let (Some(existing_map), Some(desired_map)) =
        (existing.as_object_mut(), desired.as_object_mut())
    {
        existing_map.remove("pluginSandboxCommand");
        desired_map.remove("pluginSandboxCommand");
        if existing_map == desired_map {
            return replace_bytes(path, &bytes);
        }
    }
    Err("local_install_state_integrity_failed".into())
}

fn replace_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::windows_private::write_atomic(path, bytes)
            .map_err(|_| "local_install_state_write_failed".into())
    }
    #[cfg(not(windows))]
    {
        let mut nonce = [0_u8; 16];
        OsRng.fill_bytes(&mut nonce);
        let temp = path.with_file_name(format!(
            ".{}.{}.tmp",
            path.file_name().unwrap_or_default().to_string_lossy(),
            hex_encode(&nonce)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .map_err(|_| "local_install_state_write_failed")?;
        let result = (|| {
            file.write_all(bytes)
                .map_err(|_| "local_install_state_write_failed")?;
            file.sync_all()
                .map_err(|_| "local_install_state_write_failed")?;
            fs::rename(&temp, path).map_err(|_| "local_install_state_write_failed")?;
            if let Some(parent) = path.parent() {
                File::open(parent)
                    .and_then(|f| f.sync_all())
                    .map_err(|_| "local_install_state_write_failed")?;
            }
            Ok(())
        })();
        let _ = fs::remove_file(temp);
        result
    }
}

fn publish_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(windows)]
    {
        match crate::windows_private::write_new(path, bytes) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let existing = crate::windows_private::read(path)
                    .map_err(|_| "local_install_state_write_failed")?;
                if existing == bytes {
                    Ok(())
                } else {
                    Err("local_install_state_integrity_failed".into())
                }
            }
            Err(_) => Err("local_install_state_write_failed".into()),
        }
    }
    #[cfg(not(windows))]
    {
        let mut nonce = [0_u8; 16];
        OsRng.fill_bytes(&mut nonce);
        let temp = path.with_file_name(format!(
            ".{}.{}.tmp",
            path.file_name().unwrap_or_default().to_string_lossy(),
            hex_encode(&nonce)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .map_err(|_| "local_install_state_write_failed")?;
        let result = (|| {
            file.write_all(bytes)
                .map_err(|_| "local_install_state_write_failed")?;
            file.sync_all()
                .map_err(|_| "local_install_state_write_failed")?;
            match fs::hard_link(&temp, path) {
                Ok(()) => {
                    if let Some(parent) = path.parent() {
                        File::open(parent)
                            .and_then(|f| f.sync_all())
                            .map_err(|_| "local_install_state_write_failed")?;
                    }
                    Ok(())
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    validate_private_file(path, bytes.len() as u64)?;
                    if fs::read(path).map_err(|_| "local_install_state_write_failed")? == bytes {
                        Ok(())
                    } else {
                        Err("local_install_state_integrity_failed".into())
                    }
                }
                Err(_) => Err("local_install_state_write_failed".to_string()),
            }
        })();
        let _ = fs::remove_file(temp);
        result
    }
}

fn read_installation(path: &Path) -> Result<Installation, String> {
    let metadata = symlink_metadata(path)?;
    if metadata.len() > 8192 {
        return Err("local_installation_record_invalid".into());
    }
    validate_private_file(path, metadata.len())?;
    let bytes = read_private_bytes(path).map_err(|_| "local_installation_record_invalid")?;
    serde_json::from_slice(&bytes).map_err(|_| "local_installation_record_invalid".into())
}

fn read_private_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        // Validate ownership, DACL and reparse status on the handle used to
        // read, rather than validating one lookup and reading another.
        crate::windows_private::read(path)
    }
    #[cfg(not(windows))]
    {
        fs::read(path)
    }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|_| "local_install_binary_unavailable")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("local_install_path_not_absolute".into());
    }
    Ok(path.to_path_buf())
}

fn absolute_binary(path: &Path) -> Result<PathBuf, String> {
    absolute(path)?
        .canonicalize()
        .map_err(|_| "local_install_binary_unavailable".into())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn symlink_metadata(path: &Path) -> Result<fs::Metadata, String> {
    fs::symlink_metadata(path).map_err(|_| "local_install_state_unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_install_test_child() {
        if std::env::var_os("TRADEASSEMBLY_INSTALL_TEST_SLEEP").is_some() {
            std::thread::sleep(Duration::from_secs(5));
        }
    }

    #[test]
    fn local_install_child_failures_and_timeouts_are_errors() {
        let executable = std::env::current_exe().unwrap();
        let mut bad = Command::new(&executable);
        bad.stdout(Stdio::null()).stderr(Stdio::null());
        assert_eq!(
            run_bounded_for(
                &mut bad,
                &["--invalid-install-test-option".into()],
                Duration::from_secs(2)
            )
            .unwrap_err(),
            "local_install_command_failed"
        );
        let mut slow = Command::new(executable);
        slow.env("TRADEASSEMBLY_INSTALL_TEST_SLEEP", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        assert_eq!(
            run_bounded_for(
                &mut slow,
                &[
                    "--exact".into(),
                    "local_install::tests::local_install_test_child".into()
                ],
                Duration::from_millis(30)
            )
            .unwrap_err(),
            "local_install_command_timeout"
        );
    }

    #[test]
    fn local_install_does_not_adopt_unmarked_recognized_files() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        let binary = root.join("warden");
        fs::write(&binary, b"not executed").unwrap();
        private_token(&state.join("warden.token")).unwrap();
        assert_eq!(
            prepare(&state, &binary, 8181).unwrap_err(),
            "local_install_state_unrecognized"
        );
        assert!(!state.join("installation.json").exists());
    }

    #[test]
    fn local_install_preserves_broker_locks_without_adopting_unmarked_state() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        for name in ["runtime.db.oauth.lock", "runtime.db.onboarding.lock"] {
            publish_bytes(&state.join(name), b"").unwrap();
        }
        assert_eq!(prepare_state_root(&state).unwrap(), state);
        for name in ["runtime.db.oauth.lock", "runtime.db.onboarding.lock"] {
            assert!(state.join(name).is_file());
        }
        let binary = root.join("warden");
        fs::write(&binary, b"not executed").unwrap();
        assert_eq!(
            prepare(&state, &binary, 8181).unwrap_err(),
            "local_install_state_unrecognized"
        );
        publish_bytes(&state.join("runtime.db.unknown.lock"), b"").unwrap();
        assert_eq!(
            prepare_state_root(&state).unwrap_err(),
            "local_install_state_unrecognized"
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_install_rejects_symlinked_broker_locks() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let target = root.join("lock-target");
        publish_bytes(&target, b"").unwrap();
        for name in ["runtime.db.oauth.lock", "runtime.db.onboarding.lock"] {
            let state = prepare_state_root(&root.join(name)).unwrap();
            symlink(&target, state.join(name)).unwrap();
            assert_eq!(
                prepare_state_root(&state).unwrap_err(),
                "local_install_state_symlink"
            );
        }
    }

    #[test]
    fn local_install_preserves_known_warden_recovery_marker_for_authority_validation() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        let marker = state.join("warden.sqlite.integrity-pending");
        publish_bytes(&marker, b"pending authority evidence").unwrap();
        assert_eq!(prepare_state_root(&state).unwrap(), state);
        assert_eq!(
            read_private_bytes(&marker).unwrap(),
            b"pending authority evidence"
        );
        // Recognizing Warden's recovery file is not adopting an unmarked rig
        // or asserting that its contents pass Warden's integrity verification.
        let binary = root.join("warden");
        fs::write(&binary, b"not executed").unwrap();
        assert_eq!(
            prepare(&state, &binary, 8181).unwrap_err(),
            "local_install_state_unrecognized"
        );
    }

    #[test]
    fn local_install_preserves_private_agent_auth_without_adopting_unmarked_state() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        let auth = prepare_state_root(&state.join("auth")).unwrap();
        let session = auth.join("cli-session.bin");
        publish_bytes(&session, b"opaque test session owned by identity layer").unwrap();
        assert_eq!(prepare_state_root(&state).unwrap(), state);
        assert_eq!(
            read_private_bytes(&session).unwrap(),
            b"opaque test session owned by identity layer"
        );
        let binary = root.join("warden");
        fs::write(&binary, b"not executed").unwrap();
        assert_eq!(
            prepare(&state, &binary, 8181).unwrap_err(),
            "local_install_state_unrecognized"
        );
        assert!(!state.join("installation.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn local_install_rejects_insecure_or_symlinked_agent_auth() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        let auth = prepare_state_root(&state.join("auth")).unwrap();
        fs::set_permissions(&auth, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            prepare_state_root(&state).unwrap_err(),
            "local_install_state_insecure"
        );
        fs::set_permissions(&auth, fs::Permissions::from_mode(0o700)).unwrap();
        let other = prepare_state_root(&root.join("other-state")).unwrap();
        symlink(&auth, other.join("auth")).unwrap();
        assert_eq!(
            prepare_state_root(&other).unwrap_err(),
            "local_install_state_symlink"
        );
    }

    #[test]
    fn local_install_staging_exception_is_exact_and_platform_scoped() {
        let name = ".tradeassembly-local-write-0123456789abcdef0123456789abcdef.tmp";
        assert!(private_staging_name(name));
        assert_eq!(recoverable_staging_name(name), cfg!(windows));
        for invalid in [
            ".tradeassembly-local-write-deadbeef.tmp",
            ".tradeassembly-local-write-0123456789ABCDEF0123456789ABCDEF.tmp",
            ".tradeassembly-local-write-0123456789abcdef0123456789abcdef.tmp.extra",
            ".tradeassembly-local-write-../../outside.tmp",
        ] {
            assert!(!private_staging_name(invalid));
        }
    }

    #[cfg(windows)]
    #[test]
    fn local_install_preserves_private_orphan_without_adopting_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        let orphan = state.join(".tradeassembly-local-write-0123456789abcdef0123456789abcdef.tmp");
        crate::windows_private::write_new(&orphan, b"incomplete publication").unwrap();
        assert_eq!(prepare_state_root(&state).unwrap(), state);
        assert_eq!(
            read_private_bytes(&orphan).unwrap(),
            b"incomplete publication"
        );
        // It cannot become a stable authority seed/token/installation record.
        assert!(!state.join("installation.json").exists());
        assert!(!state.join("signing.seed").exists());
        assert!(!state.join("warden.token").exists());
    }

    #[test]
    fn local_install_private_material_is_stable_and_detects_changes() {
        let root = tempfile::tempdir().unwrap();
        let state = prepare_state_root(&root.path().canonicalize().unwrap().join("state")).unwrap();
        let key = state.join("key");
        private_bytes(&key, 32).unwrap();
        let before = fs::read(&key).unwrap();
        private_bytes(&key, 32).unwrap();
        assert_eq!(fs::read(&key).unwrap(), before);
        let token = state.join("token");
        private_token(&token).unwrap();
        let before = fs::read(&token).unwrap();
        private_token(&token).unwrap();
        assert_eq!(fs::read(&token).unwrap(), before);
        let asset = state.join("asset");
        publish_or_verify_text(&asset, "original").unwrap();
        assert!(publish_or_verify_text(&asset, "modified").is_err());
        assert_eq!(fs::read(&asset).unwrap(), b"original");
    }

    #[test]
    fn local_install_rejects_relative_paths_and_unknown_state() {
        assert!(prepare_state_root(Path::new("relative")).is_err());
        let root = tempfile::tempdir().unwrap();
        let state = prepare_state_root(&root.path().canonicalize().unwrap().join("state")).unwrap();
        fs::write(state.join("unrelated"), b"preserve").unwrap();
        assert!(prepare_state_root(&state).is_err());
        assert_eq!(fs::read(state.join("unrelated")).unwrap(), b"preserve");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn local_install_normalizes_only_the_system_tmp_alias() {
        assert_eq!(
            system_state_path(Path::new("/tmp/tradeassembly-test")),
            Path::new("/private/tmp/tradeassembly-test")
        );
        assert_eq!(
            system_state_path(Path::new("/Users/example/test")),
            Path::new("/Users/example/test")
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_install_rejects_symlinks_and_insecure_existing_state() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = tempfile::tempdir().unwrap();
        let state = root.path().canonicalize().unwrap();
        let key = state.join("key");
        private_bytes(&key, 32).unwrap();
        let alias = state.join("alias");
        symlink(&key, &alias).unwrap();
        assert!(private_bytes(&alias, 32).is_err());
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(private_bytes(&key, 32).is_err());
        let directory = state.join("insecure");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare_state_root(&directory).is_err());
        assert_eq!(
            fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn local_install_rejects_changed_binary_before_execution() {
        let root = tempfile::tempdir().unwrap();
        let state = prepare_state_root(&root.path().canonicalize().unwrap().join("state")).unwrap();
        let binary = state.join("binary");
        fs::write(&binary, b"not an executable").unwrap();
        publish_json(
            &state.join("installation.json"),
            &Installation {
                schema_version: SCHEMA.into(),
                service_version: REQUIRED_WARDEN_SERVICE_VERSION.into(),
                executable: binary.display().to_string(),
                sha256: "0".repeat(64),
                port: 8181,
            },
        )
        .unwrap();
        assert_eq!(
            policy_command(&state).unwrap_err(),
            "local_installation_integrity_failed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_install_relocated_prepare_and_policy_command_preserve_enrollment() {
        use std::os::unix::fs::PermissionsExt;

        fn write_mock_warden(path: &Path, storage: &str) {
            let script = format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo 'warden 0.1.0'; exit 0; fi
if [ "$1" = "--compatibility" ]; then
  printf '%s
' '{{"schema":"warden.runtime-compatibility.v1","component":"warden","releaseVersion":"0.2.0","contracts":{{"localPolicy":"1.0.0","sqliteState":"{storage}","receiptVerification":"1.0.0"}}}}'
  exit 0
fi
exit 0
"#
            );
            fs::write(path, script).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }

        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let state = root.join("state");
        let old_warden = root.join("old/warden");
        let new_warden = root.join("new/warden");
        fs::create_dir_all(old_warden.parent().unwrap()).unwrap();
        fs::create_dir_all(new_warden.parent().unwrap()).unwrap();
        write_mock_warden(&old_warden, "2.0.0");
        prepare(&state, &old_warden, 8181).unwrap();
        fs::write(state.join("warden.sqlite"), b"sqlite").unwrap();
        let original_installation = fs::read(state.join("installation.json")).unwrap();
        let enrolled_sha = sha256_file(&old_warden).unwrap();

        // Runtime config relocation updates only pluginSandboxCommand and fails closed on other edits.
        let runtime_path = state.join("runtime.json");
        let mut relocated_config: RuntimeConfigLayer =
            serde_json::from_slice(&fs::read(&runtime_path).unwrap()).unwrap();
        relocated_config.plugin_sandbox_command = Some("/new/tradeassembly-sandbox".into());
        publish_or_relocate_runtime_config(&runtime_path, &relocated_config, true).unwrap();
        let updated: RuntimeConfigLayer =
            serde_json::from_slice(&fs::read(&runtime_path).unwrap()).unwrap();
        assert_eq!(
            updated.plugin_sandbox_command.as_deref(),
            Some("/new/tradeassembly-sandbox")
        );
        let mut tampered_config = updated;
        tampered_config.warden_sidecar_url = Some("http://127.0.0.1:9999".into());
        assert_eq!(
            publish_or_relocate_runtime_config(&runtime_path, &tampered_config, true).unwrap_err(),
            "local_install_state_integrity_failed"
        );

        // Unauthorized relocation fails before executing the new binary.
        write_mock_warden(&new_warden, "2.1.0");
        let new_sha = sha256_file(&new_warden).unwrap();
        assert_eq!(
            prepare(&state, &new_warden, 8181).unwrap_err(),
            "local_installation_integrity_failed"
        );
        assert_eq!(
            policy_command_for(&state, Some(&new_warden)).unwrap_err(),
            "local_installation_integrity_failed"
        );

        // Explicit admission allows relocated prepare and policy_command_for without altering enrollment.
        authorize_update(&state, &new_warden, 8181, &enrolled_sha, &new_sha).unwrap();
        prepare(&state, &new_warden, 8181).unwrap();
        let command = policy_command_for(&state, Some(&new_warden)).unwrap();
        assert_eq!(command.get_program(), new_warden.as_os_str());
        assert_eq!(
            fs::read(state.join("installation.json")).unwrap(),
            original_installation
        );
    }
}
