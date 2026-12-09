//! Explicit artifact admission. Never rewrite the original enrollment: an older
//! installation can still verify its original bytes after a release rollback.
use super::compatibility::RuntimeCompatibility;
use super::*;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Admission {
    schema: String,
    enrollment: Installation,
    candidate_sha256: String,
    compatibility: RuntimeCompatibility,
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn receipt(state: &Path, candidate: &str) -> Result<PathBuf, String> {
    if !digest(candidate) {
        return Err("local_install_update_digest_invalid".into());
    }
    Ok(state
        .join("auth/warden-admissions")
        .join(format!("{candidate}.json")))
}

fn private_directory(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    crate::windows_private::ensure_directory(path).map_err(|_| "local_install_state_insecure")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
            Err(_) => return Err("local_install_state_write_failed".into()),
        }
        if symlink_metadata(path)?.uid() != unsafe { libc::geteuid() } {
            return Err("local_install_state_insecure".into());
        }
    }
    validate_state_root(path).map(|_| ())
}

fn metadata(binary: &Path) -> Result<RuntimeCompatibility, String> {
    let bytes = probe(binary, "--compatibility")?;
    let contract: RuntimeCompatibility =
        serde_json::from_slice(&bytes).map_err(|_| "local_install_contract_invalid")?;
    contract.validate()?;
    Ok(contract)
}

pub(super) fn admit(
    state_dir: &Path,
    binary: &Path,
    port: u16,
    enrolled: &str,
    candidate: &str,
) -> Result<(), String> {
    if !digest(enrolled) || !digest(candidate) {
        return Err("local_install_update_digest_invalid".into());
    }
    let state = validate_state_root(state_dir)?;
    let binary = absolute_binary(binary)?;
    let saved = read_installation(&state.join("installation.json"))?;
    if saved.schema_version != SCHEMA
        || saved.service_version != REQUIRED_WARDEN_SERVICE_VERSION
        || saved.sha256 != enrolled
        || saved.executable != binary.display().to_string()
        || saved.port != port
        || port == 0
        || sha256_file(&binary)? != candidate
    {
        return Err("local_install_update_binding_failed".into());
    }
    // The invoker must authenticate the artifact and stop the service before
    // admission. Metadata is a compatibility claim, never its authentication.
    let compatibility = metadata(&binary)?;
    if sha256_file(&binary)? != candidate {
        return Err("local_install_update_binding_failed".into());
    }
    private_directory(&state.join("auth"))?;
    private_directory(&state.join("auth/warden-admissions"))?;
    publish_json(
        &receipt(&state, candidate)?,
        &Admission {
            schema: "tradeassembly.warden-admission.v1".into(),
            enrollment: saved,
            candidate_sha256: candidate.into(),
            compatibility,
        },
    )
}

pub(super) fn verify(
    state: &Path,
    saved: &Installation,
    binary: &Path,
    actual: &str,
) -> Result<(), String> {
    if saved.sha256 == actual {
        return verify_version(binary);
    }
    let path = receipt(state, actual)?;
    reject_symlinks(&path).map_err(|_| "local_installation_integrity_failed")?;
    let file = symlink_metadata(&path).map_err(|_| "local_installation_integrity_failed")?;
    if file.len() > 8192 {
        return Err("local_install_update_record_invalid".into());
    }
    validate_private_file(&path, file.len())?;
    let admission: Admission = serde_json::from_slice(
        &read_private_bytes(&path).map_err(|_| "local_install_update_record_invalid")?,
    )
    .map_err(|_| "local_install_update_record_invalid")?;
    if admission.schema != "tradeassembly.warden-admission.v1"
        || admission.enrollment != *saved
        || admission.candidate_sha256 != actual
        || admission.compatibility != metadata(binary)?
        || sha256_file(binary)? != actual
    {
        return Err("local_installation_integrity_failed".into());
    }
    admission.compatibility.validate()
}

// Read concurrently and cap output so a noisy or stuck executable cannot fill
// its pipe indefinitely or allocate unbounded memory during native startup.
fn probe(binary: &Path, argument: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut child = Command::new(binary)
        .arg(argument)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "local_install_binary_incompatible")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("local_install_binary_incompatible")?;
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.take(8193).read_to_end(&mut bytes).map(|_| bytes);
        let _ = sender.send(result);
    });
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let bytes = receiver
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|_| "local_install_binary_incompatible")?
                    .map_err(|_| "local_install_binary_incompatible")?;
                return if bytes.len() <= 8192 {
                    Ok(bytes)
                } else {
                    Err("local_install_contract_too_large".into())
                };
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("local_install_binary_incompatible".into());
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn executable(path: &Path, storage: &str) {
        let text = format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo 'warden 0.1.0'; exit 0; fi
printf '%s\n' '{{"schema":"warden.runtime-compatibility.v1","component":"warden","releaseVersion":"0.2.0","contracts":{{"localPolicy":"1.0.0","sqliteState":"{storage}","receiptVerification":"1.0.0"}}}}'
"#
        );
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn enrollment(binary: &Path) -> Installation {
        Installation {
            schema_version: SCHEMA.into(),
            service_version: REQUIRED_WARDEN_SERVICE_VERSION.into(),
            executable: binary.display().to_string(),
            sha256: sha256_file(binary).unwrap(),
            port: 8181,
        }
    }

    #[test]
    fn explicit_admission_is_idempotent_bound_and_preserves_rollback_and_secrets() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        let binary = root.join("warden");
        executable(&binary, "2.0.0");
        let original = fs::read(&binary).unwrap();
        let saved = enrollment(&binary);
        publish_json(&state.join("installation.json"), &saved).unwrap();
        publish_bytes(&state.join("signing.seed"), &[42; 32]).unwrap();
        let original_record = fs::read(state.join("installation.json")).unwrap();
        executable(&binary, "2.1.0");
        let candidate = sha256_file(&binary).unwrap();
        assert!(verify(&state, &saved, &binary, &candidate).is_err());
        assert!(admit(&state, &binary, 8182, &saved.sha256, &candidate).is_err());
        assert!(admit(&state, &binary, 8181, &"0".repeat(64), &candidate).is_err());
        assert!(admit(&state, &binary, 8181, &saved.sha256, &"0".repeat(64)).is_err());
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| admit(&state, &binary, 8181, &saved.sha256, &candidate).unwrap());
            }
        });
        verify(&state, &saved, &binary, &candidate).unwrap();
        assert_eq!(
            fs::read(state.join("installation.json")).unwrap(),
            original_record
        );
        assert_eq!(fs::read(state.join("signing.seed")).unwrap(), vec![42; 32]);
        // Original Core accepts the existing auth directory during setup.
        prepare_state_root(&state).unwrap();
        fs::write(&binary, original).unwrap();
        verify(&state, &saved, &binary, &saved.sha256).unwrap();
    }

    #[test]
    fn incompatible_or_tampered_replacements_cannot_be_admitted() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        let binary = root.join("warden");
        executable(&binary, "2.0.0");
        let saved = enrollment(&binary);
        publish_json(&state.join("installation.json"), &saved).unwrap();
        executable(&binary, "3.0.0");
        let candidate = sha256_file(&binary).unwrap();
        assert!(admit(&state, &binary, 8181, &saved.sha256, &candidate).is_err());
        assert!(!receipt(&state, &candidate).unwrap().exists());
        executable(&binary, "2.1.0");
        let candidate = sha256_file(&binary).unwrap();
        admit(&state, &binary, 8181, &saved.sha256, &candidate).unwrap();
        executable(&binary, "2.2.0");
        assert!(verify(&state, &saved, &binary, &candidate).is_err());
        assert!(receipt(&state, "../../unsafe").is_err());
    }
}
