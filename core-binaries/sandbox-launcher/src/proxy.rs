use crate::policy::ValidatedPolicy;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAX_HEADER_BYTES: usize = 32 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(30);

pub struct AllowlistProxy {
    port: u16,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl AllowlistProxy {
    pub fn start(policy: ValidatedPolicy) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let loop_shutdown = Arc::clone(&shutdown);
        let policy = Arc::new(policy);

        let accept_thread = thread::spawn(move || {
            while !loop_shutdown.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let conn_policy = Arc::clone(&policy);
                        thread::spawn(move || {
                            let _ = handle_connection(stream, &conn_policy);
                        });
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            port,
            shutdown,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for AllowlistProxy {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn send_error(stream: &mut TcpStream, status: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()
}

enum UpstreamError {
    Forbidden,
    BadGateway,
}

fn resolve_allowed_addrs(
    policy: &ValidatedPolicy,
    host: &str,
    port: u16,
) -> Option<Vec<SocketAddr>> {
    if !policy.is_host_allowed(host) {
        return None;
    }
    let clean_host = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        return policy
            .is_ip_allowed(host, ip)
            .then(|| vec![SocketAddr::new(ip, port)]);
    }
    let addrs: Vec<SocketAddr> = (clean_host, port)
        .to_socket_addrs()
        .ok()?
        .filter(|addr| policy.is_ip_allowed(host, addr.ip()))
        .collect();
    (!addrs.is_empty()).then_some(addrs)
}

fn connect_allowed(
    policy: &ValidatedPolicy,
    host: &str,
    port: u16,
) -> Result<TcpStream, UpstreamError> {
    let addrs = resolve_allowed_addrs(policy, host, port).ok_or(UpstreamError::Forbidden)?;
    for addr in addrs {
        if let Ok(conn) = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            return Ok(conn);
        }
    }
    Err(UpstreamError::BadGateway)
}

fn parse_connect_target(target: &str) -> Option<(String, u16)> {
    if let Some(rest) = target.strip_prefix('[') {
        let (host, after) = rest.split_once("]:")?;
        let port = after.parse::<u16>().ok()?;
        return (!host.is_empty() && port > 0).then(|| (host.to_string(), port));
    }
    let (host, port_str) = target.rsplit_once(':')?;
    if host.is_empty() || host.contains(':') {
        return None;
    }
    let port = port_str.parse::<u16>().ok()?;
    (port > 0).then(|| (host.to_string(), port))
}

fn parse_http_proxy_target(target: &str) -> Option<(String, u16, String)> {
    let rest = target.strip_prefix("http://")?;
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(ipv6) = authority.strip_prefix('[') {
        if let Some((h, port_str)) = ipv6.split_once("]:") {
            let p = port_str.parse::<u16>().ok()?;
            (h.to_string(), p)
        } else {
            let h = ipv6.strip_suffix(']')?;
            (h.to_string(), 80)
        }
    } else if let Some((h, port_str)) = authority.rsplit_once(':') {
        let p = port_str.parse::<u16>().ok()?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty() || port == 0 {
        return None;
    }
    Some((host, port, path_and_query.to_string()))
}

fn read_request_head(reader: &mut BufReader<&TcpStream>) -> io::Result<Vec<String>> {
    let mut lines = Vec::new();
    let mut total_bytes = 0usize;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
        }
        total_bytes += read;
        if total_bytes > MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "headers too large",
            ));
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            return Ok(lines);
        }
        lines.push(trimmed.to_string());
    }
}

fn handle_connection(mut stream: TcpStream, policy: &ValidatedPolicy) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;

    let lines = {
        let mut reader = BufReader::new(&stream);
        match read_request_head(&mut reader) {
            Ok(lines) if !lines.is_empty() => lines,
            _ => return send_error(&mut stream, "400 Bad Request"),
        }
    };

    let mut parts = lines[0].split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return send_error(&mut stream, "400 Bad Request");
    };
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return send_error(&mut stream, "400 Bad Request");
    }

    if method == "CONNECT" {
        let Some((host, port)) = parse_connect_target(target) else {
            return send_error(&mut stream, "400 Bad Request");
        };
        let upstream = match connect_allowed(policy, &host, port) {
            Ok(conn) => conn,
            Err(UpstreamError::Forbidden) => return send_error(&mut stream, "403 Forbidden"),
            Err(UpstreamError::BadGateway) => return send_error(&mut stream, "502 Bad Gateway"),
        };
        upstream.set_read_timeout(Some(IO_TIMEOUT))?;
        upstream.set_write_timeout(Some(IO_TIMEOUT))?;
        stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
        stream.flush()?;
        return tunnel_bidirectional(stream, upstream);
    }

    let Some((host, port, origin_target)) = parse_http_proxy_target(target) else {
        return send_error(&mut stream, "400 Bad Request");
    };
    let mut upstream = match connect_allowed(policy, &host, port) {
        Ok(conn) => conn,
        Err(UpstreamError::Forbidden) => return send_error(&mut stream, "403 Forbidden"),
        Err(UpstreamError::BadGateway) => return send_error(&mut stream, "502 Bad Gateway"),
    };
    upstream.set_read_timeout(Some(IO_TIMEOUT))?;
    upstream.set_write_timeout(Some(IO_TIMEOUT))?;

    let mut content_length = 0usize;
    let mut request_head = format!("{method} {origin_target} {version}\r\n");
    for header in &lines[1..] {
        if let Some((name, value)) = header.split_once(':') {
            let lower = name.trim().to_ascii_lowercase();
            if matches!(lower.as_str(), "proxy-connection" | "connection") {
                continue;
            }
            if lower == "content-length" {
                content_length = value.trim().parse::<usize>().unwrap_or(0);
            }
            request_head.push_str(header);
            request_head.push_str("\r\n");
        }
    }
    request_head.push_str("Connection: close\r\n\r\n");
    upstream.write_all(request_head.as_bytes())?;
    if content_length > 0 {
        let mut limited = (&stream).take(content_length as u64);
        io::copy(&mut limited, &mut upstream)?;
    }
    upstream.flush()?;
    let _ = upstream.shutdown(Shutdown::Write);
    io::copy(&mut upstream, &mut stream)?;
    stream.flush()
}

fn tunnel_bidirectional(client: TcpStream, upstream: TcpStream) -> io::Result<()> {
    let mut client_read = client.try_clone()?;
    let mut upstream_write = upstream.try_clone()?;
    let mut upstream_read = upstream;
    let mut client_write = client;

    let forward = thread::spawn(move || {
        let _ = io::copy(&mut client_read, &mut upstream_write);
        let _ = upstream_write.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut upstream_read, &mut client_write);
    let _ = client_write.shutdown(Shutdown::Write);
    let _ = forward.join();
    Ok(())
}
