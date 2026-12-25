// Copyright (c) 2026 OptionLab LLC. All rights reserved.

#![cfg(target_os = "windows")]

use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use tempfile::tempdir;

fn powershell_path() -> PathBuf {
    let sys_root = std::env::var_os("SystemRoot").expect("SystemRoot");
    let candidate = PathBuf::from(sys_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    assert!(candidate.is_file(), "powershell.exe must exist");
    candidate
}

fn strip_verbatim(path: &std::path::Path) -> PathBuf {
    let raw = path.to_string_lossy();
    PathBuf::from(raw.strip_prefix(r"\\?\").unwrap_or(&raw))
}

fn ps_single_quoted(path: &std::path::Path) -> String {
    strip_verbatim(path)
        .display()
        .to_string()
        .replace('\'', "''")
}

fn sandbox_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tradeassembly-sandbox"))
}

fn write_settings(dir: &std::path::Path, value: serde_json::Value) -> PathBuf {
    let path = dir.join("settings.json");
    fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    path
}

#[test]
fn appcontainer_piped_stdio_args_and_env_scrubbing() {
    let tmp = tempdir().unwrap();
    let root = strip_verbatim(&tmp.path().canonicalize().unwrap());
    let probe_script = root.join("probe.ps1");
    fs::write(
        &probe_script,
        "Write-Output ('ARG=' + $args[0])\r\n\
         Write-Output ('SECRET=' + $env:TRADEASSEMBLY_SECRET_LEAK)\r\n\
         whoami /groups /fo csv /nh\r\n",
    )
    .unwrap();
    let settings = write_settings(
        &root,
        json!({
            "network": { "allowedDomains": [], "deniedDomains": [], "allowUnixSockets": [], "allowLocalBinding": false },
            "filesystem": {
                "denyRead": [],
                "allowRead": [probe_script.display().to_string()],
                "allowWrite": [],
                "denyWrite": []
            },
            "allowAppleEvents": false
        }),
    );

    let output = Command::new(sandbox_bin())
        .arg("--settings")
        .arg(&settings)
        .arg(powershell_path())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &probe_script.display().to_string(),
            "argument with spaces & ; intact",
        ])
        .env("TRADEASSEMBLY_SECRET_LEAK", "must-be-scrubbed")
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "launcher failed (code {:?}): stdout={stdout} stderr={stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("ARG=argument with spaces & ; intact"),
        "stdout missing preserved argument: {stdout}"
    );
    assert!(
        stdout.contains("SECRET=\r\n") || stdout.contains("SECRET=\n"),
        "leaked env var in child: {stdout}"
    );
    assert!(
        stdout.contains("S-1-15-2-"),
        "child process did not run with AppContainer SID: {stdout}"
    );
}

#[test]
fn appcontainer_enforces_fs_acls_and_leaves_zero_orphaned_aces() {
    let tmp = tempdir().unwrap();
    let root = strip_verbatim(&tmp.path().canonicalize().unwrap());
    let allow_read_file = root.join("allowed_read.txt");
    let allow_write_file = root.join("allowed_write.txt");
    let deny_read_file = root.join("denied_read.txt");
    let deny_write_file = root.join("denied_write.txt");

    fs::write(&allow_read_file, "visible-secret-data").unwrap();
    fs::write(&allow_write_file, "initial").unwrap();
    fs::write(&deny_read_file, "top-secret-denied").unwrap();
    fs::write(&deny_write_file, "immutable-content").unwrap();

    let settings = write_settings(
        &root,
        json!({
            "network": { "allowedDomains": [], "deniedDomains": [], "allowUnixSockets": [], "allowLocalBinding": false },
            "filesystem": {
                "denyRead": [deny_read_file.display().to_string()],
                "allowRead": [allow_read_file.display().to_string(), deny_write_file.display().to_string()],
                "allowWrite": [allow_write_file.display().to_string()],
                "denyWrite": [deny_write_file.display().to_string()]
            },
            "allowAppleEvents": false
        }),
    );

    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         $r = [System.IO.File]::ReadAllText('{}'); if ($r -ne 'visible-secret-data') {{ exit 21 }}; \
         [System.IO.File]::WriteAllText('{}', 'updated-by-sandbox'); \
         try {{ [void][System.IO.File]::ReadAllText('{}'); exit 22 }} catch {{ }}; \
         try {{ [System.IO.File]::WriteAllText('{}', 'tampered'); exit 23 }} catch {{ }}; \
         exit 0",
        ps_single_quoted(&allow_read_file),
        ps_single_quoted(&allow_write_file),
        ps_single_quoted(&deny_read_file),
        ps_single_quoted(&deny_write_file),
    );

    let output = Command::new(sandbox_bin())
        .arg("--settings")
        .arg(&settings)
        .arg(powershell_path())
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "FS ACL test failed (code {:?}): stdout={} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&allow_write_file).unwrap(),
        "updated-by-sandbox"
    );
    assert_eq!(
        fs::read_to_string(&deny_write_file).unwrap(),
        "immutable-content"
    );

    // Inspect DACLs after exit: zero temporary AppContainer SIDs (S-1-15-2-<4-tuples>) may remain.
    for path in [
        &allow_read_file,
        &allow_write_file,
        &deny_read_file,
        &deny_write_file,
    ] {
        let icacls = Command::new("icacls").arg(path).output().unwrap();
        let text = String::from_utf8_lossy(&icacls.stdout);
        for line in text.lines() {
            assert!(
                !line.contains("S-1-15-2-"),
                "orphaned AppContainer ACE found on {}: {line}",
                path.display()
            );
        }
    }
}

#[test]
fn offline_appcontainer_blocks_all_network_including_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let settings = write_settings(
        &root,
        json!({
            "network": { "allowedDomains": [], "deniedDomains": [], "allowUnixSockets": [], "allowLocalBinding": false },
            "filesystem": { "denyRead": [], "allowRead": [], "allowWrite": [], "denyWrite": [] },
            "allowAppleEvents": false
        }),
    );

    let script = format!(
        "try {{ $c = [System.Net.Sockets.TcpClient]::new('127.0.0.1', {}); $c.Close(); exit 10 }} catch {{ exit 0 }}",
        addr.port()
    );
    let output = Command::new(sandbox_bin())
        .arg("--settings")
        .arg(&settings)
        .arg(powershell_path())
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "offline network test failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        listener.accept().is_err(),
        "offline AppContainer escaped to loopback"
    );
}

#[test]
fn proxied_wfp_appcontainer_allows_allowlisted_host_and_blocks_direct_bypass() {
    let allowed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let allowed_addr = allowed_listener.local_addr().unwrap();
    let blocked_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    blocked_listener.set_nonblocking(true).unwrap();
    let blocked_addr = blocked_listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        let (mut conn, _) = allowed_listener.accept().unwrap();
        let mut buf = [0u8; 512];
        let _ = conn.read(&mut buf);
        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .unwrap();
    });

    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let settings = write_settings(
        &root,
        json!({
            "network": {
                "allowedDomains": ["localhost"],
                "deniedDomains": [],
                "allowUnixSockets": [],
                "allowLocalBinding": true
            },
            "filesystem": { "denyRead": [], "allowRead": [], "allowWrite": [], "denyWrite": [] },
            "allowAppleEvents": false
        }),
    );

    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         if ([string]::IsNullOrEmpty($env:HTTP_PROXY)) {{ exit 31 }}; \
         $u = [Uri]$env:HTTP_PROXY; \
         $enc = [System.Text.Encoding]::ASCII; \
         $c = [System.Net.Sockets.TcpClient]::new($u.Host, $u.Port); \
         $s = $c.GetStream(); \
         $req = $enc.GetBytes(\"GET http://localhost:{}/ok HTTP/1.1`r`nHost: localhost:{}`r`nConnection: close`r`n`r`n\"); \
         $s.Write($req, 0, $req.Length); \
         $resp = [System.IO.StreamReader]::new($s, $enc).ReadToEnd(); \
         $c.Close(); \
         if (-not $resp.Contains('200 OK') -or -not $resp.EndsWith('ok')) {{ exit 32 }}; \
         $cB = [System.Net.Sockets.TcpClient]::new($u.Host, $u.Port); \
         $sB = $cB.GetStream(); \
         $reqB = $enc.GetBytes(\"GET http://blocked.example/ HTTP/1.1`r`nHost: blocked.example`r`nConnection: close`r`n`r`n\"); \
         $sB.Write($reqB, 0, $reqB.Length); \
         $respB = [System.IO.StreamReader]::new($sB, $enc).ReadToEnd(); \
         $cB.Close(); \
         if (-not $respB.Contains('403')) {{ exit 33 }}; \
         try {{ $c1 = [System.Net.Sockets.TcpClient]::new('127.0.0.1', {}); $c1.Close(); exit 34 }} catch {{ }}; \
         try {{ $c2 = [System.Net.Sockets.TcpClient]::new('127.0.0.1', {}); $c2.Close(); exit 35 }} catch {{ }}; \
         exit 0",
        allowed_addr.port(),
        allowed_addr.port(),
        allowed_addr.port(),
        blocked_addr.port(),
    );

    let output = Command::new(sandbox_bin())
        .arg("--settings")
        .arg(&settings)
        .arg(powershell_path())
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .unwrap();
    let _ = TcpListener::bind("127.0.0.1:0");
    if output.status.success() {
        server.join().unwrap();
    }
    assert!(
        output.status.success(),
        "WFP proxied AppContainer test failed (code {:?}): stdout={} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        blocked_listener.accept().is_err(),
        "AppContainer bypassed WFP filter to direct loopback port"
    );
}
