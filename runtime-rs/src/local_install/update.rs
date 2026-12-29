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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate_executable: Option<String>,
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

fn receipt_for(
    state: &Path,
    saved: &Installation,
    candidate: &str,
    binary: &str,
) -> Result<PathBuf, String> {
    if saved.executable == binary {
        return receipt(state, candidate);
    }
    if !digest(candidate) {
        return Err("local_install_update_digest_invalid".into());
    }
    let path_hash = hex_encode(&Sha256::digest(binary.as_bytes()));
    Ok(state
        .join("auth/warden-admissions")
        .join(format!("{candidate}-{path_hash}.json")))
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
    let binary_str = binary
        .to_str()
        .ok_or("local_install_update_binding_failed")?;
    let saved = read_installation(&state.join("installation.json"))?;
    if saved.schema_version != SCHEMA
        || saved.service_version != REQUIRED_WARDEN_SERVICE_VERSION
        || saved.sha256 != enrolled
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
    let candidate_executable = (saved.executable != binary_str).then(|| binary_str.to_owned());
    let path = receipt_for(&state, &saved, candidate, binary_str)?;
    private_directory(&state.join("auth"))?;
    private_directory(&state.join("auth/warden-admissions"))?;
    publish_json(
        &path,
        &Admission {
            schema: "tradeassembly.warden-admission.v1".into(),
            enrollment: saved,
            candidate_sha256: candidate.into(),
            candidate_executable,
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
    let binary_str = binary
        .to_str()
        .ok_or("local_installation_integrity_failed")?;
    if saved.executable == binary_str && saved.sha256 == actual {
        return verify_version(binary);
    }
    let path = receipt_for(state, saved, actual, binary_str)?;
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
    let expected_executable = (saved.executable != binary_str).then_some(binary_str);
    if admission.schema != "tradeassembly.warden-admission.v1"
        || admission.enrollment != *saved
        || admission.candidate_sha256 != actual
        || admission.candidate_executable.as_deref() != expected_executable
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

    #[test]
    fn relocated_upgrade_is_admitted_without_rewriting_enrollment_and_preserves_rollback() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        let old_dir = root.join("old-app");
        let new_dir = root.join("new-app");
        let other_dir = root.join("other-app");
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();
        fs::create_dir_all(&other_dir).unwrap();
        let old_binary = old_dir.join("warden");
        let new_binary = new_dir.join("warden");
        let other_binary = other_dir.join("warden");
        executable(&old_binary, "2.0.0");
        let saved = enrollment(&old_binary);
        publish_json(&state.join("installation.json"), &saved).unwrap();
        publish_bytes(&state.join("signing.seed"), &[9; 32]).unwrap();
        let original_record = fs::read(state.join("installation.json")).unwrap();
        // Simulate prior CI/app directory removed before upgrade launch.
        fs::remove_dir_all(&old_dir).unwrap();
        executable(&new_binary, "2.1.0");
        fs::copy(&new_binary, &other_binary).unwrap();
        let candidate = sha256_file(&new_binary).unwrap();

        assert!(verify(&state, &saved, &new_binary, &candidate).is_err());
        assert!(admit(&state, &new_binary, 8182, &saved.sha256, &candidate).is_err());
        assert!(admit(&state, &new_binary, 8181, &"0".repeat(64), &candidate).is_err());
        assert!(admit(&state, &new_binary, 8181, &saved.sha256, &"0".repeat(64)).is_err());
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope
                    .spawn(|| admit(&state, &new_binary, 8181, &saved.sha256, &candidate).unwrap());
            }
        });
        verify(&state, &saved, &new_binary, &candidate).unwrap();
        // Admission is bound to the exact relocated executable path.
        assert!(verify(&state, &saved, &other_binary, &candidate).is_err());
        // Original enrollment and signing key are preserved intact.
        assert_eq!(
            fs::read(state.join("installation.json")).unwrap(),
            original_record
        );
        assert_eq!(fs::read(state.join("signing.seed")).unwrap(), vec![9; 32]);
        // Tampering with the relocated candidate fails verification.
        executable(&new_binary, "2.2.0");
        assert!(verify(&state, &saved, &new_binary, &candidate).is_err());
        // Restoring the original app at the enrolled path still verifies without a receipt.
        fs::create_dir_all(&old_dir).unwrap();
        executable(&old_binary, "2.0.0");
        verify(&state, &saved, &old_binary, &saved.sha256).unwrap();
    }

    #[test]
    fn relocated_same_bytes_requires_admission_and_supports_multiple_moves() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let state = prepare_state_root(&root.join("state")).unwrap();
        let first = root.join("downloads/warden");
        let second = root.join("applications/warden");
        let third = root.join("custom/warden");
        for binary in [&first, &second, &third] {
            fs::create_dir_all(binary.parent().unwrap()).unwrap();
        }
        executable(&first, "2.0.0");
        let saved = enrollment(&first);
        publish_json(&state.join("installation.json"), &saved).unwrap();
        let original_record = fs::read(state.join("installation.json")).unwrap();
        fs::copy(&first, &second).unwrap();
        fs::copy(&first, &third).unwrap();
        assert!(verify(&state, &saved, &second, &saved.sha256).is_err());
        admit(&state, &second, 8181, &saved.sha256, &saved.sha256).unwrap();
        verify(&state, &saved, &second, &saved.sha256).unwrap();
        assert!(verify(&state, &saved, &third, &saved.sha256).is_err());
        admit(&state, &third, 8181, &saved.sha256, &saved.sha256).unwrap();
        verify(&state, &saved, &third, &saved.sha256).unwrap();
        verify(&state, &saved, &second, &saved.sha256).unwrap();
        verify(&state, &saved, &first, &saved.sha256).unwrap();
        assert_eq!(
            fs::read(state.join("installation.json")).unwrap(),
            original_record
        );
    }
}
