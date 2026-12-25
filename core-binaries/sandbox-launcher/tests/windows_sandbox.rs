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
    let settings = write_settings(
        &root,
        json!({
            "network": { "allowedDomains": [], "deniedDomains": [], "allowUnixSockets": [], "allowLocalBinding": false },
            "filesystem": { "denyRead": [], "allowRead": [], "allowWrite": [], "denyWrite": [] },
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
            "-Command",
            "[Console]::WriteLine('ARGS=' + ([Environment]::GetCommandLineArgs()[-2..-1] -join '|')); [Console]::WriteLine('SECRET=' + $env:TRADEASSEMBLY_SECRET_LEAK); whoami.exe /groups /fo csv /nh; #",
            "argument with spaces & ; intact",
            r#"quoted "arg" and \trail\"#,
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
        stdout.contains(r#"ARGS=argument with spaces & ; intact|quoted "arg" and \trail\"#),
        "stdout missing preserved arguments: {stdout}"
    );
    assert!(
        stdout.contains("SECRET=\r\n") || stdout.contains("SECRET=\n"),
        "leaked env var in child: {stdout}"
    );
    assert!(
        stdout.contains("S-1-16-4096"),
        "child process did not run at AppContainer Low Mandatory Level: {stdout}"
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
    let allow_dir = root.join("allow_dir");
    let allowed_sibling = allow_dir.join("allowed_sibling.txt");
    let nested_denied_read = allow_dir.join("nested_denied.txt");
    let write_dir = root.join("write_dir");
    let write_denied_read = write_dir.join("write_secret.txt");
    let deny_dir = root.join("deny_dir");
    let plugin_dir = deny_dir.join("plugin_dir");
    let plugin_entry = plugin_dir.join("entry.txt");

    fs::create_dir_all(&allow_dir).unwrap();
    fs::create_dir_all(&write_dir).unwrap();
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(&allow_read_file, "visible-secret-data").unwrap();
    fs::write(&allow_write_file, "initial").unwrap();
    fs::write(&deny_read_file, "top-secret-denied").unwrap();
    fs::write(&deny_write_file, "immutable-content").unwrap();
    fs::write(&allowed_sibling, "sibling-ok").unwrap();
    fs::write(&nested_denied_read, "nested-denied").unwrap();
    fs::write(&write_denied_read, "must-not-read-or-clobber").unwrap();
    fs::write(&plugin_entry, "plugin-ok").unwrap();

    let settings = write_settings(
        &root,
        json!({
            "network": { "allowedDomains": [], "deniedDomains": [], "allowUnixSockets": [], "allowLocalBinding": false },
            "filesystem": {
                "denyRead": [
                    deny_read_file.display().to_string(),
                    nested_denied_read.display().to_string(),
                    write_denied_read.display().to_string(),
                    deny_dir.display().to_string()
                ],
                "allowRead": [
                    allow_read_file.display().to_string(),
                    deny_write_file.display().to_string(),
                    allow_dir.display().to_string(),
                    plugin_dir.display().to_string()
                ],
                "allowWrite": [
                    allow_write_file.display().to_string(),
                    write_dir.display().to_string()
                ],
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
         $s = [System.IO.File]::ReadAllText('{}'); if ($s -ne 'sibling-ok') {{ exit 29 }}; \
         try {{ [void][System.IO.File]::ReadAllText('{}'); exit 24 }} catch {{ }}; \
         try {{ [void][System.IO.File]::ReadAllText('{}'); exit 25 }} catch {{ }}; \
         try {{ [System.IO.File]::WriteAllText('{}', 'clobbered'); exit 26 }} catch {{ }}; \
         try {{ [System.IO.File]::Delete('{}'); exit 27 }} catch {{ }}; \
         $p = [System.IO.File]::ReadAllText('{}'); if ($p -ne 'plugin-ok') {{ exit 28 }}; \
         exit 0",
        ps_single_quoted(&allow_read_file),
        ps_single_quoted(&allow_write_file),
        ps_single_quoted(&deny_read_file),
        ps_single_quoted(&deny_write_file),
        ps_single_quoted(&allowed_sibling),
        ps_single_quoted(&nested_denied_read),
        ps_single_quoted(&write_denied_read),
        ps_single_quoted(&write_denied_read),
        ps_single_quoted(&write_denied_read),
        ps_single_quoted(&plugin_entry),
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
    assert_eq!(
        fs::read_to_string(&write_denied_read).unwrap(),
        "must-not-read-or-clobber"
    );

    // Inspect DACLs after exit: zero temporary AppContainer SIDs (S-1-15-2-<4-tuples>) may remain.
    for path in [
        &allow_read_file,
        &allow_write_file,
        &deny_read_file,
        &deny_write_file,
        &allow_dir,
        &allowed_sibling,
        &nested_denied_read,
        &write_dir,
        &write_denied_read,
        &deny_dir,
        &plugin_dir,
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
    let blocked_udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    blocked_udp.set_nonblocking(true).unwrap();
    let blocked_udp_addr = blocked_udp.local_addr().unwrap();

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
         try {{ $c6 = [System.Net.Sockets.TcpClient]::new([System.Net.Sockets.AddressFamily]::InterNetworkV6); $c6.Connect([System.Net.IPAddress]::IPv6Loopback, {}); $c6.Close(); exit 36 }} catch {{ }}; \
         try {{ $udp = [System.Net.Sockets.UdpClient]::new(); $udp.Connect('127.0.0.1', {}); [void]$udp.Send([byte[]](1), 1); $udp.Close() }} catch {{ }}; \
         try {{ $ln = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0); $ln.Start(); $ln.Stop(); exit 38 }} catch {{ }}; \
         exit 0",
        allowed_addr.port(),
        allowed_addr.port(),
        allowed_addr.port(),
        blocked_addr.port(),
        blocked_addr.port(),
        blocked_udp_addr.port(),
    );

    let output = Command::new(sandbox_bin())
        .arg("--settings")
        .arg(&settings)
        .arg(powershell_path())
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .unwrap();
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
    let mut udp_buf = [0u8; 16];
    assert!(
        blocked_udp.recv_from(&mut udp_buf).is_err(),
        "AppContainer bypassed WFP filter with direct UDP"
    );
}

#[test]
fn concurrent_proxied_appcontainers_do_not_corrupt_loopback_or_acls() {
    let tmp = tempdir().unwrap();
    let root = strip_verbatim(&tmp.path().canonicalize().unwrap());
    let shared_file = root.join("shared.txt");
    fs::write(&shared_file, "shared-ok").unwrap();

    let mut handles = Vec::new();
    for idx in 0..2 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = conn.read(&mut buf);
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
        });

        let settings = root.join(format!("settings-{idx}.json"));
        fs::write(
            &settings,
            serde_json::to_vec_pretty(&json!({
                "network": {
                    "allowedDomains": ["localhost"],
                    "deniedDomains": [],
                    "allowUnixSockets": [],
                    "allowLocalBinding": true
                },
                "filesystem": {
                    "denyRead": [],
                    "allowRead": [shared_file.display().to_string()],
                    "allowWrite": [],
                    "denyWrite": []
                },
                "allowAppleEvents": false
            }))
            .unwrap(),
        )
        .unwrap();

        let shared_arg = ps_single_quoted(&shared_file);
        handles.push(std::thread::spawn(move || {
            let script = format!(
                "$ErrorActionPreference = 'Stop'; \
                 if ([System.IO.File]::ReadAllText('{}') -ne 'shared-ok') {{ exit 41 }}; \
                 $u = [Uri]$env:HTTP_PROXY; \
                 $enc = [System.Text.Encoding]::ASCII; \
                 $c = [System.Net.Sockets.TcpClient]::new($u.Host, $u.Port); \
                 $s = $c.GetStream(); \
                 $req = $enc.GetBytes(\"GET http://localhost:{}/ok HTTP/1.1`r`nHost: localhost:{}`r`nConnection: close`r`n`r`n\"); \
                 $s.Write($req, 0, $req.Length); \
                 $resp = [System.IO.StreamReader]::new($s, $enc).ReadToEnd(); \
                 $c.Close(); \
                 if (-not $resp.Contains('200 OK') -or -not $resp.EndsWith('ok')) {{ exit 42 }}; \
                 exit 0",
                shared_arg,
                addr.port(),
                addr.port(),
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
                "concurrent proxied AppContainer {idx} failed (code {:?}): stdout={} stderr={}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            server.join().unwrap();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    let icacls = Command::new("icacls").arg(&shared_file).output().unwrap();
    let text = String::from_utf8_lossy(&icacls.stdout);
    for line in text.lines() {
        assert!(
            !line.contains("S-1-15-2-"),
            "orphaned AppContainer ACE found on shared file: {line}"
        );
    }
}
