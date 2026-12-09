// Copyright (c) 2026 OptionLab LLC. All rights reserved.

use std::path::{Path, PathBuf};
use tradeassembly_distribution::{install, package, Result};

fn option(args: &[String], name: &str) -> Result<Option<String>> {
    let matches: Vec<_> = args
        .iter()
        .enumerate()
        .filter(|(_, v)| v.as_str() == name)
        .collect();
    if matches.len() > 1 {
        return Err("duplicate_option".into());
    }
    matches
        .first()
        .map(|(i, _)| {
            args.get(i + 1)
                .filter(|v| !v.starts_with("--"))
                .cloned()
                .ok_or_else(|| "option_value_required".into())
        })
        .transpose()
}
fn required(args: &[String], name: &str) -> Result<String> {
    option(args, name)?.ok_or_else(|| format!("required_option:{name}"))
}
fn execute(args: &[String]) -> Result<i32> {
    let exe = std::env::current_exe().map_err(|_| "installer_path_unavailable")?;
    let facade = exe.file_stem().and_then(|s| s.to_str()) == Some("tradeassembly");
    let root = if facade {
        exe.parent()
            .and_then(Path::parent)
            .ok_or("facade_path_invalid")?
            .to_owned()
    } else {
        option(args, "--root")?
            .map(|path| Ok(PathBuf::from(path)))
            .unwrap_or_else(install::default_root)?
    };
    if facade && !matches!(args.first().map(String::as_str), Some("distribution")) {
        return install::run(&root, args);
    }
    let args = if facade { &args[1..] } else { args };
    let command = args.first().map(String::as_str).unwrap_or("help");
    let value = match command {
        "install" | "upgrade" => {
            let package = exe.parent().ok_or("package_path_invalid")?;
            let port = option(args, "--warden-port")?
                .unwrap_or_else(|| "8181".into())
                .parse()
                .map_err(|_| "warden_port_invalid")?;
            install::install(
                package,
                &root,
                command == "upgrade" || args.iter().any(|s| s == "--upgrade"),
                port,
            )?
        }
        "status" => install::status(&root)?,
        "update-plan" => {
            use base64::{engine::general_purpose::STANDARD, Engine as _};
            use std::io::Read;
            fn bounded_file(path: &str) -> Result<Vec<u8>> {
                let mut bytes = Vec::new();
                std::fs::File::open(path)
                    .map_err(|_| "update_input_unavailable")?
                    .take(65_537)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "update_input_unavailable")?;
                if bytes.len() > 65_536 {
                    return Err("update_metadata_limit".into());
                }
                Ok(bytes)
            }
            let installed: tradeassembly_distribution::updates::Installation =
                serde_json::from_slice(&bounded_file(&required(args, "--installation")?)?)
                    .map_err(|_| "update_installation_invalid")?;
            let decision = if matches!(
                installed.profile,
                tradeassembly_distribution::updates::UpdateProfile::Stable {}
            ) {
                let envelope = bounded_file(&required(args, "--manifest")?)?;
                let key: [u8; 32] = STANDARD
                    .decode(required(args, "--public-key")?)
                    .map_err(|_| "update_key_invalid")?
                    .try_into()
                    .map_err(|_| "update_key_invalid")?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| "update_clock_invalid")?
                    .as_secs();
                if let Some(path) = option(args, "--pq-public-key")? {
                    let trust = tradeassembly_distribution::updates::HybridUpdateTrust::new(
                        key,
                        &bounded_file(&path)?,
                    )?;
                    tradeassembly_distribution::updates::plan_hybrid(
                        &installed, &envelope, &trust, now,
                    )?
                } else {
                    tradeassembly_distribution::updates::plan(&installed, &envelope, &key, now)?
                }
            } else {
                tradeassembly_distribution::updates::plan(&installed, &[], &[0; 32], 0)?
            };
            serde_json::to_value(decision).map_err(|_| "update_output_invalid")?
        }
        "update-renewal-plan" => {
            use base64::{engine::general_purpose::STANDARD, Engine as _};
            use std::io::Read;
            let allowed = [
                "--proof",
                "--expected-proof-sha256",
                "--previous-manifest",
                "--expected-previous-sha256",
                "--public-key",
                "--sequence",
            ];
            if args.len() != 13
                || args[1..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .any(|pair| !allowed.contains(&pair[0].as_str()))
            {
                return Err("renewal_options_invalid".into());
            }
            let bounded = |path: &str| -> Result<Vec<u8>> {
                let meta =
                    std::fs::symlink_metadata(path).map_err(|_| "renewal_input_unavailable")?;
                if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 65_536 {
                    return Err("renewal_input_type_or_limit".into());
                }
                let mut bytes = Vec::new();
                std::fs::File::open(path)
                    .map_err(|_| "renewal_input_unavailable")?
                    .take(65_537)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "renewal_input_unavailable")?;
                if bytes.len() > 65_536 {
                    return Err("renewal_input_type_or_limit".into());
                }
                Ok(bytes)
            };
            let key: [u8; 32] = STANDARD
                .decode(required(args, "--public-key")?)
                .map_err(|_| "update_key_invalid")?
                .try_into()
                .map_err(|_| "update_key_invalid")?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "publication_clock_invalid")?
                .as_secs();
            tradeassembly_distribution::update_publication::prepare_renewal(
                &bounded(&required(args, "--proof")?)?,
                &required(args, "--expected-proof-sha256")?,
                &bounded(&required(args, "--previous-manifest")?)?,
                &required(args, "--expected-previous-sha256")?,
                &key,
                required(args, "--sequence")?
                    .parse()
                    .map_err(|_| "renewal_sequence_invalid")?,
                now,
            )?
        }
        "update-publication-verify"
        | "update-publication-sign"
        | "update-publication-sign-hybrid" => {
            use std::io::{Read, Write};
            let hybrid = command == "update-publication-sign-hybrid";
            let signing = command != "update-publication-verify";
            let common = [
                "--proof",
                "--expected-proof-sha256",
                "--payload",
                "--output",
            ];
            let hybrid_options = [
                "--public-key",
                "--pq-public-key",
                "--ed25519-signature",
                "--ml-dsa65-signature",
            ];
            let expected_len = if hybrid {
                17
            } else if signing {
                9
            } else {
                7
            };
            if args.len() != expected_len
                || args[1..].as_chunks::<2>().0.iter().any(|pair| {
                    let flag = pair[0].as_str();
                    !(common.contains(&flag) && (signing || flag != "--output")
                        || hybrid && hybrid_options.contains(&flag))
                })
            {
                return Err("publication_options_invalid".into());
            }
            let bounded = |path: &str| -> Result<Vec<u8>> {
                let metadata =
                    std::fs::symlink_metadata(path).map_err(|_| "publication_input_unavailable")?;
                if !metadata.is_file()
                    || metadata.file_type().is_symlink()
                    || metadata.len() > 65_536
                {
                    return Err("publication_input_type_or_limit".into());
                }
                let mut bytes = Vec::new();
                std::fs::File::open(path)
                    .map_err(|_| "publication_input_unavailable")?
                    .take(65_537)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "publication_input_unavailable")?;
                if bytes.len() > 65_536 {
                    return Err("publication_input_type_or_limit".into());
                }
                Ok(bytes)
            };
            let proof = bounded(&required(args, "--proof")?)?;
            let payload = bounded(&required(args, "--payload")?)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "publication_clock_invalid")?
                .as_secs();
            let verified = tradeassembly_distribution::update_publication::verify(
                &proof,
                &required(args, "--expected-proof-sha256")?,
                &payload,
                now,
            )?;
            let receipt = verified.receipt();
            if signing {
                let output = PathBuf::from(required(args, "--output")?);
                if !output.is_absolute() || std::fs::symlink_metadata(&output).is_ok() {
                    return Err("publication_output_exists_or_not_absolute".into());
                }
                let bytes = if hybrid {
                    use base64::{engine::general_purpose::STANDARD, Engine as _};
                    use tradeassembly_distribution::updates::HybridUpdateTrust;
                    let public_key = STANDARD
                        .decode(required(args, "--public-key")?)
                        .map_err(|_| "update_key_invalid")?
                        .try_into()
                        .map_err(|_| "update_key_invalid")?;
                    let pq_public_key = bounded(&required(args, "--pq-public-key")?)?;
                    let trust = HybridUpdateTrust::new(public_key, &pq_public_key)?;
                    let signed = verified.sign_hybrid(
                        &trust,
                        |_| {
                            bounded(&required(args, "--ed25519-signature")?)?
                                .try_into()
                                .map_err(|_| "update_signature_invalid".into())
                        },
                        |_| bounded(&required(args, "--ml-dsa65-signature")?),
                    )?;
                    serde_json::to_vec(&signed)
                } else {
                    // This is the only production-key access. It is unreachable until
                    // the exact approved proof and payload have been captured/checked.
                    let signed = verified.sign_with_key(|| {
                        use base64::{engine::general_purpose::STANDARD, Engine as _};
                        let encoded = std::env::var("TRADEASSEMBLY_BINARY_UPDATE_SIGNING_KEY")
                            .map_err(|_| "publication_signing_key_missing")?;
                        if encoded.len() != 44 {
                            return Err("publication_signing_key_invalid".into());
                        }
                        STANDARD
                            .decode(encoded)
                            .map_err(|_| "publication_signing_key_invalid")?
                            .try_into()
                            .map_err(|_| "publication_signing_key_invalid".into())
                    })?;
                    serde_json::to_vec(&signed)
                }
                .map_err(|_| "publication_output_encode_failed")?;
                let mut options = std::fs::OpenOptions::new();
                options.create_new(true).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut file = options
                    .open(&output)
                    .map_err(|_| "publication_output_exists_or_unavailable")?;
                file.write_all(&bytes)
                    .and_then(|()| file.sync_all())
                    .map_err(|_| "publication_output_write_failed")?;
                serde_json::json!({"signed":true,"output":output,"verification":receipt,"published":false})
            } else {
                receipt
            }
        }
        "rollback" => install::rollback(&root)?,
        "run" => return install::run(&root, &args[1..]),
        "freeze-native" => {
            tradeassembly_distribution::native::freeze(
                Path::new(&required(args, "--input")?),
                Path::new(&required(args, "--metadata")?),
                Path::new(&required(args, "--parent")?),
                Path::new(&required(args, "--out")?),
            )?;
            serde_json::json!({"frozen":true,"qualified":false})
        }
        "describe-native-inputs" => tradeassembly_distribution::native::describe_inputs(
            Path::new(&required(args, "--input")?),
            &required(args, "--core-revision")?,
            &required(args, "--warden-revision")?,
            Path::new(&required(args, "--out")?),
        )?,
        "describe-candidate" => tradeassembly_distribution::candidate::describe(
            Path::new(&required(args, "--bundle")?),
            Path::new(&required(args, "--parent")?),
            &required(args, "--version")?,
            Path::new(&required(args, "--out")?),
        )?,
        "pack" => package::pack(
            Path::new(&required(args, "--bundle")?),
            Path::new(&required(args, "--parent")?),
            &required(args, "--version")?,
            Path::new(&required(args, "--installer")?),
            option(args, "--candidate-descriptor")?
                .as_deref()
                .map(Path::new),
            Path::new(&required(args, "--out")?),
        )?,
        "qualify" => tradeassembly_distribution::qualify::qualify(
            Path::new(&required(args, "--candidate")?),
            option(args, "--baseline-package")?
                .as_deref()
                .map(Path::new),
            Path::new(&required(args, "--controlled-broker")?),
            Path::new(&required(args, "--source")?),
            Path::new(&required(args, "--out")?),
        )?,
        "verify" => package::verify_matrix(
            Path::new(&required(args, "--evidence")?),
            !args.iter().any(|arg| arg == "--candidate"),
        )?,
        "verify-native" => package::verify_native(
            Path::new(&required(args, "--evidence")?),
            &required(args, "--target")?,
        )?,
        "verify-github-builds" => package::verify_github_builds(
            Path::new(&required(args, "--evidence")?),
            &required(args, "--target")?,
            &required(args, "--core-revision")?,
            &required(args, "--warden-revision")?,
            &required(args, "--alpaca-revision")?,
            Path::new(&required(args, "--source")?),
        )?,
        "extract-github-builds" => package::extract_github_builds(
            Path::new(&required(args, "--evidence")?),
            &required(args, "--target")?,
            &required(args, "--core-revision")?,
            &required(args, "--warden-revision")?,
            &required(args, "--alpaca-revision")?,
            Path::new(&required(args, "--source")?),
            Path::new(&required(args, "--out")?),
        )?,
        "capture-registry" => package::capture_registry(Path::new(&required(args, "--evidence")?))?,
        "qualify-registry" => tradeassembly_distribution::registry_qualify::capture(
            Path::new(&required(args, "--evidence")?),
            Path::new(&required(args, "--baseline-package")?),
            Path::new(&required(args, "--source")?),
        )?,
        "help" | "--help" => {
            println!("Offline metadata signer: update-publication-verify --proof JSON --expected-proof-sha256 APPROVED_DIGEST --payload JSON; update-publication-sign with the same inputs plus --output NEW_ABSOLUTE_FILE. The signer reads only the approved metadata key environment variable after proof verification. Neither command publishes or contacts Apple.");
            println!("Hybrid metadata assembly: update-publication-sign-hybrid uses the same proof, digest, payload and output inputs, plus --public-key BASE64 --pq-public-key SPKI_DER --ed25519-signature RAW --ml-dsa65-signature RAW. Detached signers sign the exact payload bytes prefixed by tradeassembly.binary-update.v1 or tradeassembly.binary-update.hybrid.v2 respectively, followed by a NUL in each domain prefix.");
            println!("Update preparation: update-plan --installation JSON --manifest JSON --public-key BASE64 [--pq-public-key SPKI_DER] (offline signature/policy check only; no download or installation; key must come from trusted release configuration).");
            println!("TradeAssembly distribution: install [--root ABSOLUTE_PATH] [--warden-port PORT], upgrade, status, rollback, run CORE_ARGS. No strategy is created or activated. Maintainers: describe-native-inputs --input STAGING --core-revision SHA --warden-revision SHA --out NEW_NATIVE_INPUTS_JSON; freeze-native --input STAGING --metadata JSON --parent LOCK --out NEW_PATH (native host required; not qualification); describe-candidate --bundle FROZEN --parent LOCK --version PRERELEASE --out NEW_DIRECTORY/candidate-descriptor.json; pack --bundle PATH --parent LOCK --version PRERELEASE --installer BINARY [--candidate-descriptor FILE] --out NEW_PATH; qualify --candidate DIR --baseline-package MAC_BASELINE_DIR --controlled-broker BINARY --source CORE_CHECKOUT --out NEW_EVIDENCE_DIR; verify-github-builds --evidence DIRECTORY --target TRIPLE --core-revision SHA --warden-revision SHA --alpaca-revision SHA --source CORE_CHECKOUT (native build provenance and SDK tree only); extract-github-builds --evidence DIRECTORY --target TRIPLE --core-revision SHA --warden-revision SHA --alpaca-revision SHA --source CORE_CHECKOUT --out NEW_DIRECTORY (validated binary transport only); verify --evidence DIRECTORY [--candidate]; verify-native --evidence DIRECTORY --target aarch64-apple-darwin (native constituent only); capture-registry --evidence DIRECTORY (read-only npm capture after candidate qualification).");
            println!("Registry qualification: qualify-registry --evidence ABSOLUTE_DIR --baseline-package ABSOLUTE_FROZEN_MAC_PACKAGE --source ABSOLUTE_CORE_CHECKOUT (Mac ARM64; requires actual published registry capture; preserves native receipts).");
            return Ok(0);
        }
        _ => return install::run(&root, args),
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&value).map_err(|_| "output_encode_failed")?
    );
    Ok(0)
}
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let status = match execute(&args) {
        Ok(code) => code,
        Err(code) => {
            eprintln!("{}", serde_json::json!({"ok":false,"code":code}));
            1
        }
    };
    std::process::exit(status);
}
