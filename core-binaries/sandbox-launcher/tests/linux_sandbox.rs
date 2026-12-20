#[cfg(target_os = "linux")]
#[test]
fn real_linux_sandbox_enforces_stdio_proc_self_symlinks_and_netns_proxy() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use tempfile::tempdir;

    let dir = tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canon");
    let work = root.join("work");
    let secret_dir = root.join("secret");
    let secret_file = secret_dir.join("key.txt");
    let link_to_secret = work.join("link_secret");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&secret_dir).unwrap();
    std::fs::write(&secret_file, b"TOP_SECRET").unwrap();
    std::os::unix::fs::symlink(&secret_dir, &link_to_secret).unwrap();

    let py = PathBuf::from("/usr/bin/python3");
    if !py.is_file() {
        return;
    }

    // 1. Offline mode: stdin/stdout works, /proc/self/exe works, parent /proc/<ppid> and symlink deny_read fail, raw TCP fails.
    let host_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host_port = host_listener.local_addr().unwrap().port();
    let settings_offline = dir.path().join("offline.json");
    std::fs::write(
        &settings_offline,
        serde_json::json!({
            "network": { "allowedDomains": [], "deniedDomains": [], "allowLocalBinding": false, "allowUnixSockets": [] },
            "filesystem": {
                "denyRead": [secret_dir.to_str().unwrap()],
                "allowRead": [work.to_str().unwrap()],
                "allowWrite": [],
                "denyWrite": []
            }
        })
        .to_string(),
    )
    .unwrap();

    let script_offline = work.join("check_offline.py");
    std::fs::write(
        &script_offline,
        format!(
            r#"import os, socket, sys
assert sys.stdin.read().strip() == "hello-pipe"
assert os.path.realpath("/proc/self/exe")
ppid = {ppid}
for blocked in [{secret:?}, {link:?}, f"/proc/{{ppid}}/cmdline"]:
    try:
        open(blocked, "rb").read()
        raise AssertionError(f"unexpected read access to {{blocked}}")
    except OSError:
        pass
try:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(1.0)
    s.connect(("127.0.0.1", {host_port}))
    raise AssertionError("unexpected AF_INET connect succeeded offline")
except OSError:
    pass
sys.stdout.write("offline-ok\n")
"#,
            ppid = std::process::id(),
            secret = secret_file.to_str().unwrap(),
            link = link_to_secret.to_str().unwrap(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script_offline, std::fs::Permissions::from_mode(0o755)).unwrap();

    let bin_path = PathBuf::from(env!("CARGO_BIN_EXE_tradeassembly-sandbox"));
    let mut child = Command::new(&bin_path)
        .arg("--settings")
        .arg(&settings_offline)
        .arg(&py)
        .arg(&script_offline)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn offline sandbox");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"hello-pipe\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "offline sandbox test failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "offline-ok");

    // 2. Proxied mode: direct TCP to host_port MUST fail (isolated CLONE_NEWNET has no host route!),
    //    while HTTP_PROXY connects through AllowlistProxy only to allowlisted domain (and rejects others).
    let proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target_port = proxy_listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = proxy_listener.accept() {
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\npong");
        }
    });

    let settings_proxy = dir.path().join("proxy.json");
    std::fs::write(
        &settings_proxy,
        serde_json::json!({
            "network": { "allowedDomains": ["localhost"], "deniedDomains": [], "allowLocalBinding": true, "allowUnixSockets": [] },
            "filesystem": { "denyRead": [], "allowRead": [work.to_str().unwrap()], "allowWrite": [], "denyWrite": [] }
        })
        .to_string(),
    )
    .unwrap();

    let script_proxy = work.join("check_proxy.py");
    std::fs::write(
        &script_proxy,
        format!(
            r#"import socket, sys, urllib.request
# Direct connect to host port outside proxy must fail inside isolated netns
try:
    s = socket.create_connection(("127.0.0.1", {host_port}), timeout=1.0)
    raise AssertionError("direct TCP escaped isolated netns!")
except OSError:
    pass
# Disallowed domain via proxy must fail
try:
    urllib.request.urlopen("http://example.com/", timeout=2.0)
    raise AssertionError("disallowed domain succeeded through proxy!")
except Exception:
    pass
# Allowlisted localhost through proxy must succeed
body = urllib.request.urlopen("http://localhost:{target_port}/", timeout=3.0).read().decode()
assert body == "pong", f"unexpected body: {{body!r}}"
sys.stdout.write("proxy-ok\n")
"#,
        ),
    )
    .unwrap();
    let proxy_out = Command::new(&bin_path)
        .arg("--settings")
        .arg(&settings_proxy)
        .arg(&py)
        .arg(&script_proxy)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn proxied sandbox");
    assert!(
        proxy_out.status.success(),
        "proxied sandbox test failed: stderr={}",
        String::from_utf8_lossy(&proxy_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&proxy_out.stdout).trim(),
        "proxy-ok"
    );
}
