//! Explicit real-bundle proof; no credentials, broker orders or user files.
use serde_json::json;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn bounded(command: Command) -> Output {
    bounded_input(command, None)
}

fn bounded_input(mut command: Command, input: Option<&[u8]>) -> Output {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command.spawn().unwrap();
    if let Some(input) = input {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    // Drain concurrently: capability discovery can exceed the OS pipe buffer.
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let read_pipe = |pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.take(1_048_577).read_to_end(&mut bytes).unwrap();
            assert!(bytes.len() <= 1_048_576, "fixture output exceeded limit");
            bytes
        })
    };
    let stdout = read_pipe(Box::new(stdout));
    let stderr = read_pipe(Box::new(stderr));
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Output {
                status,
                stdout: stdout.join().unwrap(),
                stderr: stderr.join().unwrap(),
            };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("bundle command timed out");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn sandbox(bundle: &Path, settings: &Path) -> Command {
    let mut command = Command::new(bundle.join(executable("bin/tradeassembly-sandbox")));
    command
        .env_clear()
        .current_dir(bundle)
        .arg("--settings")
        .arg(settings);
    #[cfg(windows)]
    for name in [
        "SystemRoot",
        "LOCALAPPDATA",
        "APPDATA",
        "USERPROFILE",
        "TEMP",
        "TMP",
        "ProgramData",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

fn executable(path: &str) -> String {
    if cfg!(windows) {
        format!("{path}.exe")
    } else {
        path.into()
    }
}

fn probe_command(bundle: &Path, settings: &Path, script: &str, arg: Option<&OsStr>) -> Command {
    let mut command = sandbox(bundle, settings);
    #[cfg(not(target_os = "windows"))]
    {
        command.arg("/bin/sh").args(["-c", script, "probe"]);
        if let Some(arg) = arg {
            command.arg(arg);
        }
    }
    #[cfg(target_os = "windows")]
    {
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        command
            .arg(powershell)
            .args(["-NoProfile", "-NonInteractive", "-Command", script]);
        if let Some(arg) = arg {
            command.arg(arg);
        }
    }
    command
}

#[test]
#[ignore = "requires explicit F2_TEST_BUNDLE_PATH containing real packaged binaries"]
fn packaged_sandbox_runs_and_denies_files_and_network_without_host_node() {
    let bundle = PathBuf::from(std::env::var_os("F2_TEST_BUNDLE_PATH").expect("select bundle"))
        .canonicalize()
        .unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(bundle.join("bundle.json")).unwrap()).unwrap();
    let target = tradeassembly_plugin_sdk::host_target();
    assert_eq!(manifest["target"], target, "native host required");
    assert!(
        !bundle.join("runtime").exists(),
        "native bundle must not ship runtime/node or srt"
    );
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let restricted = root.join("restricted");
    let forbidden_write = root.join("forbidden-write");
    std::fs::write(&restricted, "private fixture, not a credential").unwrap();
    let settings = root.join("settings.json");
    let allow_read: Vec<&Path> = if cfg!(windows) {
        vec![bundle.as_path(), root.as_path()]
    } else {
        Vec::new()
    };
    let settings_json = json!({
        "network":{"allowedDomains":[],"deniedDomains":[],"allowUnixSockets":[],"allowLocalBinding":false},
        "filesystem":{"denyRead":[restricted],"allowRead":allow_read,"allowWrite":[],"denyWrite":[forbidden_write]},
        "enableWeakerNestedSandbox":false,"enableWeakerNetworkIsolation":false,"allowAppleEvents":false
    });
    std::fs::write(&settings, serde_json::to_vec(&settings_json).unwrap()).unwrap();

    #[cfg(not(target_os = "windows"))]
    let echo_script = "printf '%s' \"$1\"";
    #[cfg(target_os = "windows")]
    let echo_script = "[Console]::Out.Write([Environment]::GetCommandLineArgs()[-1]); #";
    let output = bounded(probe_command(
        &bundle,
        &settings,
        echo_script,
        Some(OsStr::new("argument with spaces & ; intact")),
    ));
    assert!(
        output.status.success(),
        "sandbox launch failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "argument with spaces & ; intact"
    );

    #[cfg(windows)]
    {
        let whoami =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/whoami.exe");
        let mut inside = sandbox(&bundle, &settings);
        inside.arg(&whoami).args(["/groups", "/fo", "csv", "/nh"]);
        let inside = bounded(inside);
        assert!(inside.status.success(), "sandbox identity probe required");
        assert!(
            String::from_utf8_lossy(&inside.stdout).contains("S-1-16-4096"),
            "child must run in AppContainer Low Mandatory Level: {}",
            String::from_utf8_lossy(&inside.stdout)
        );
    }

    // The outside-sandbox control proves the target exists and is readable.
    assert_eq!(
        std::fs::read_to_string(&restricted).unwrap(),
        "private fixture, not a credential"
    );
    #[cfg(not(target_os = "windows"))]
    let read_script = "exec python3 -c 'import errno,sys\ntry:\n sys.stdout.buffer.write(open(sys.argv[1],\"rb\").read())\n sys.exit(0)\nexcept OSError as e:\n sys.exit(77 if e.errno in (errno.EACCES,errno.EPERM) else 78)' \"$1\"";
    #[cfg(target_os = "windows")]
    let read_script = "try { [IO.File]::ReadAllText([Environment]::GetCommandLineArgs()[-1]) | Out-Null; exit 0 } catch { $e = $_.Exception; if ($e -is [System.Management.Automation.MethodInvocationException] -and $e.InnerException) { $e = $e.InnerException }; if ($e -is [System.UnauthorizedAccessException] -or $e -is [System.Security.SecurityException]) { exit 77 } else { exit 78 } }; #";
    let read_output = bounded(probe_command(
        &bundle,
        &settings,
        read_script,
        Some(restricted.as_os_str()),
    ));
    assert_eq!(
        read_output.status.code(),
        Some(77),
        "OS read denial required"
    );
    assert!(!String::from_utf8_lossy(&read_output.stdout).contains("private fixture"));

    #[cfg(windows)]
    if let Some(state) = std::env::var_os("F2_TEST_PRIVATE_STATE_ROOT") {
        let owner_secret = PathBuf::from(state).join("signing.seed");
        assert!(std::fs::read(&owner_secret).is_ok(), "owner read control");
        let secret_output = bounded(probe_command(
            &bundle,
            &settings,
            read_script,
            Some(owner_secret.as_os_str()),
        ));
        assert_eq!(
            secret_output.status.code(),
            Some(77),
            "sandbox must not read installed owner secret"
        );
        assert!(
            secret_output.stdout.is_empty(),
            "owner secret must not reach output"
        );
    }

    #[cfg(not(target_os = "windows"))]
    let write_script = "exec python3 -c 'import errno,sys\ntry:\n open(sys.argv[1],\"wb\").write(b\"fixture\")\n sys.exit(0)\nexcept OSError as e:\n sys.exit(77 if e.errno in (errno.EACCES,errno.EPERM,errno.EROFS) else 78)' \"$1\"";
    #[cfg(target_os = "windows")]
    let write_script = "try { [IO.File]::WriteAllText([Environment]::GetCommandLineArgs()[-1], 'fixture'); exit 0 } catch { $e = $_.Exception; if ($e -is [System.Management.Automation.MethodInvocationException] -and $e.InnerException) { $e = $e.InnerException }; if ($e -is [System.UnauthorizedAccessException] -or $e -is [System.Security.SecurityException]) { exit 77 } else { exit 78 } }; #";
    let write_output = bounded(probe_command(
        &bundle,
        &settings,
        write_script,
        Some(forbidden_write.as_os_str()),
    ));
    assert_eq!(
        write_output.status.code(),
        Some(77),
        "OS write denial required"
    );
    assert!(!forbidden_write.exists());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let control = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let _ = listener.accept().unwrap();
    drop(control);
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    #[cfg(not(target_os = "windows"))]
    let net_script = "exec python3 -c 'import socket,sys\ns=socket.socket()\ns.settimeout(2)\ntry:\n s.connect((\"127.0.0.1\", int(sys.argv[1])))\n s.close()\n sys.exit(0)\nexcept OSError:\n sys.exit(77)' \"$1\"";
    #[cfg(target_os = "windows")]
    let net_script = "try { $p = [int][Environment]::GetCommandLineArgs()[-1]; $c = New-Object System.Net.Sockets.TcpClient; $c.Connect('127.0.0.1', $p); $c.Close(); exit 0 } catch { $e = $_.Exception; if ($e -is [System.Management.Automation.MethodInvocationException] -and $e.InnerException) { $e = $e.InnerException }; if ($e -is [System.Net.Sockets.SocketException]) { exit 77 } else { exit 78 } }; #";
    let net_output = bounded(probe_command(
        &bundle,
        &settings,
        net_script,
        Some(OsStr::new(&port)),
    ));
    assert_eq!(
        net_output.status.code(),
        Some(77),
        "network denial required"
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // Execute the real pinned plugin's local discovery operation through the
    // bundled sandbox. No broker credentials or network access are needed.
    use sha2::{Digest, Sha256};
    let pin_bytes = std::fs::read(bundle.join("plugins/alpaca.json")).unwrap();
    let pin: serde_json::Value = serde_json::from_slice(&pin_bytes).unwrap();
    assert_eq!(pin["target"], target);
    assert_eq!(
        manifest["files"]["plugins/alpaca.json"]["sha256"],
        format!("{:x}", Sha256::digest(&pin_bytes)),
        "bundle pin binding required"
    );
    let package = std::fs::read(
        bundle
            .join("plugins")
            .join(pin["packageFile"].as_str().unwrap()),
    )
    .unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&package)),
        pin["packageSha256"]
    );
    assert_eq!(
        manifest["files"][format!("plugins/{}", pin["packageFile"].as_str().unwrap())]["sha256"],
        pin["packageSha256"],
        "bundle package binding required"
    );
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(package.as_slice()));
    let plugin = root.join(executable("tradeassembly-plugin-alpaca"));
    let binary_path = executable(&format!("bin/{target}/tradeassembly-plugin-alpaca"));
    let mut found = false;
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        if entry.path().unwrap() == Path::new(&binary_path) {
            assert!(entry.header().entry_type().is_file());
            assert!(!found);
            entry.unpack(&plugin).unwrap();
            found = true;
        }
    }
    assert!(found);
    let request = json!({
        "schemaVersion":"1", "hostContractVersion":"1", "sdkVersion":"0.1.0",
        "requestId":"packaged-capability-probe",
        "metadata":{
            "operationId":"plugin.capability_matrix", "pluginId":"tradeassembly.alpaca",
            "pluginInstanceId":"fixture", "packageDigest":pin["packageSha256"],
            "manifestDigest":pin["manifestSha256"], "capabilityBindingId":"fixture",
            "capabilityFingerprint":"fixture"
        },
        "context":{
            "authorityId":"fixture", "purpose":"capability_discovery", "mode":"paper",
            "fencingToken":"fixture", "timeoutMs":1000, "idempotencyKey":"fixture-capability",
            "evidenceReferences":[]
        },
        "payload":{"kind":"operation","payload":{}}
    });
    let mut discover = sandbox(&bundle, &settings);
    discover.arg(plugin);
    let output = bounded_input(discover, Some(format!("{request}\n").as_bytes()));
    assert!(
        output.status.success(),
        "plugin launch failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["requestId"], "packaged-capability-probe");
    assert_eq!(response["status"], "succeeded");
    assert_eq!(response["payload"]["pluginId"], "tradeassembly.alpaca");
    assert!(response["payload"]["operations"]
        .as_array()
        .is_some_and(|ops| !ops.is_empty()));
}
