use serde::Deserialize;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;
pub const MAX_DOMAINS: usize = 128;
pub const MAX_DOMAIN_BYTES: usize = 1_024;
pub const MAX_DOMAINS_BYTES: usize = 32 * 1024;
pub const MAX_PATH_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxSettings {
    #[serde(default)]
    pub network: NetworkPolicy,
    #[serde(default)]
    pub filesystem: FilesystemPolicy,
    #[serde(default)]
    pub allow_apple_events: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkPolicy {
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub denied_domains: Vec<String>,
    #[serde(default)]
    pub allow_unix_sockets: Vec<String>,
    #[serde(default)]
    pub allow_local_binding: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesystemPolicy {
    #[serde(default)]
    pub deny_read: Vec<String>,
    #[serde(default)]
    pub allow_read: Vec<String>,
    #[serde(default)]
    pub allow_write: Vec<String>,
    #[serde(default)]
    pub deny_write: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ValidatedPolicy {
    pub allowed_domains: BTreeSet<String>,
    pub denied_domains: BTreeSet<String>,
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    pub allow_unix_sockets: Vec<String>,
    pub allow_local_binding: bool,
    pub deny_read: Vec<String>,
    pub allow_read: Vec<String>,
    pub allow_write: Vec<String>,
    pub deny_write: Vec<String>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub allow_apple_events: bool,
}

impl ValidatedPolicy {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let metadata =
            std::fs::symlink_metadata(path).map_err(|_| "settings file unavailable".to_string())?;
        if !metadata.file_type().is_file() {
            return Err("settings path must be a regular file".to_string());
        }
        if metadata.len() > MAX_SETTINGS_BYTES as u64 {
            return Err("settings file exceeds size limit".to_string());
        }
        let file = File::open(path).map_err(|_| "settings file unreadable".to_string())?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take((MAX_SETTINGS_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "settings read failed".to_string())?;
        if bytes.len() > MAX_SETTINGS_BYTES {
            return Err("settings file exceeds size limit".to_string());
        }
        let parsed: SandboxSettings =
            serde_json::from_slice(&bytes).map_err(|_| "settings JSON invalid".to_string())?;
        Self::from_settings(parsed)
    }

    pub fn from_settings(settings: SandboxSettings) -> Result<Self, String> {
        let allowed_domains = validate_domains(&settings.network.allowed_domains)?;
        let denied_domains = validate_domains(&settings.network.denied_domains)?;
        let allow_unix_sockets = validate_paths(&settings.network.allow_unix_sockets)?;
        let deny_read = validate_paths(&settings.filesystem.deny_read)?;
        let allow_read = validate_paths(&settings.filesystem.allow_read)?;
        let allow_write = validate_paths(&settings.filesystem.allow_write)?;
        let deny_write = validate_paths(&settings.filesystem.deny_write)?;
        Ok(Self {
            allowed_domains,
            denied_domains,
            allow_unix_sockets,
            allow_local_binding: settings.network.allow_local_binding,
            deny_read,
            allow_read,
            allow_write,
            deny_write,
            allow_apple_events: settings.allow_apple_events,
        })
    }

    pub fn needs_proxy(&self) -> bool {
        !self.allowed_domains.is_empty()
    }

    pub fn is_host_allowed(&self, raw_host: &str) -> bool {
        let normalized = normalize_host_token(raw_host);
        if normalized.is_empty() {
            return false;
        }
        !self.denied_domains.contains(&normalized) && self.allowed_domains.contains(&normalized)
    }

    pub fn is_ip_allowed(&self, raw_host: &str, address: IpAddr) -> bool {
        let host = normalize_host_token(raw_host);
        let loopback_host = matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1");
        match address {
            IpAddr::V4(v4) => {
                if self.allow_local_binding && loopback_host && v4.is_loopback() {
                    return true;
                }
                !(v4.is_private()
                    || v4.is_loopback()
                    || v4.is_link_local()
                    || v4.is_broadcast()
                    || v4.is_documentation()
                    || v4.is_unspecified()
                    || v4.is_multicast()
                    || is_ipv4_cgnat_or_metadata(v4)
                    || v4.octets()[0] == 0
                    || v4.octets()[0] >= 224)
            }
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    return self.is_ip_allowed(&host, IpAddr::V4(v4));
                }
                if self.allow_local_binding && loopback_host && v6.is_loopback() {
                    return true;
                }
                !(v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || is_ipv6_unique_local(v6)
                    || is_ipv6_link_local(v6))
            }
        }
    }
}

fn normalize_host_token(raw_host: &str) -> String {
    let trimmed = raw_host.trim().to_ascii_lowercase();
    trimmed
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(&trimmed)
        .trim_end_matches('.')
        .to_string()
}

fn validate_domains(values: &[String]) -> Result<BTreeSet<String>, String> {
    if values.len() > MAX_DOMAINS {
        return Err("too many domains".to_string());
    }
    let mut total_bytes = 0usize;
    let mut normalized = BTreeSet::new();
    for raw in values {
        if raw.len() > MAX_DOMAIN_BYTES {
            return Err("domain exceeds length limit".to_string());
        }
        total_bytes = total_bytes
            .checked_add(raw.len())
            .ok_or_else(|| "domain byte count overflow".to_string())?;
        if total_bytes > MAX_DOMAINS_BYTES {
            return Err("domains exceed total limit".to_string());
        }
        let candidate = raw.trim().to_ascii_lowercase();
        if candidate.is_empty()
            || candidate.contains('*')
            || candidate.contains(':')
            || candidate.contains('/')
            || candidate.contains('@')
            || candidate
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err("invalid domain entry".to_string());
        }
        normalized.insert(candidate);
    }
    Ok(normalized)
}

fn validate_paths(values: &[String]) -> Result<Vec<String>, String> {
    let mut result = Vec::with_capacity(values.len());
    for raw in values {
        if raw.is_empty()
            || raw.len() > MAX_PATH_BYTES
            || raw.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n'))
        {
            return Err("invalid filesystem path".to_string());
        }
        result.push(raw.clone());
    }
    Ok(result)
}

fn is_ipv4_cgnat_or_metadata(address: Ipv4Addr) -> bool {
    let octets = address.octets();
    (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || address == Ipv4Addr::new(100, 100, 100, 200)
}

fn is_ipv6_unique_local(address: Ipv6Addr) -> bool {
    address.segments()[0] & 0xfe00 == 0xfc00
}

fn is_ipv6_link_local(address: Ipv6Addr) -> bool {
    address.segments()[0] & 0xffc0 == 0xfe80
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn policy_with_local(allow_local_binding: bool) -> ValidatedPolicy {
        ValidatedPolicy {
            allowed_domains: BTreeSet::from(["example.com".to_string()]),
            denied_domains: BTreeSet::new(),
            allow_local_binding,
            deny_read: Vec::new(),
            allow_read: Vec::new(),
            allow_write: Vec::new(),
            deny_write: Vec::new(),
            allow_unix_sockets: Vec::new(),
            allow_apple_events: false,
        }
    }

    #[test]
    fn ipv4_mapped_ipv6_is_filtered_by_ipv4_rules() {
        let p = policy_with_local(false);
        let mapped_loopback: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
        let mapped_metadata: IpAddr = "::ffff:169.254.169.254".parse().unwrap();
        let mapped_private: IpAddr = "::ffff:10.0.0.1".parse().unwrap();
        let mapped_public: IpAddr = "::ffff:93.184.216.34".parse().unwrap();

        assert!(!p.is_ip_allowed("localhost", mapped_loopback));
        assert!(!p.is_ip_allowed("example.com", mapped_metadata));
        assert!(!p.is_ip_allowed("example.com", mapped_private));
        assert!(p.is_ip_allowed("example.com", mapped_public));

        let p_local = policy_with_local(true);
        assert!(p_local.is_ip_allowed("localhost", mapped_loopback));
        assert!(!p_local.is_ip_allowed("localhost", mapped_metadata));
    }
}
