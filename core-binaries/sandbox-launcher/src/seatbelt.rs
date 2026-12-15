use crate::policy::ValidatedPolicy;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
struct PathRule {
    path: String,
    allow: bool,
}

pub fn build_profile(policy: &ValidatedPolicy, proxy_port: Option<u16>) -> Result<String, String> {
    let mut rules = String::from("(version 1)\n(allow default)\n");
    rules.push_str("(deny file-write*)\n(allow file-write* (literal \"/dev/null\"))\n");

    let mut read_rules = Vec::new();
    for raw in &policy.deny_read {
        for expanded in expand_path(raw)? {
            read_rules.push(PathRule {
                path: expanded,
                allow: false,
            });
        }
    }
    for raw in &policy.allow_read {
        for expanded in expand_path(raw)? {
            for ancestor in ancestor_dirs(Path::new(&expanded)) {
                let escaped = escape_sbpl(&ancestor)?;
                rules.push_str(&format!(
                    "(allow file-read-metadata (literal \"{escaped}\"))\n"
                ));
            }
            read_rules.push(PathRule {
                path: expanded,
                allow: true,
            });
        }
    }
    // Shorter paths first; at equal length, allow before deny so explicit deny wins last-match-wins.
    read_rules.sort_by(|a, b| {
        a.path
            .len()
            .cmp(&b.path.len())
            .then_with(|| b.allow.cmp(&a.allow))
            .then_with(|| a.path.cmp(&b.path))
    });
    read_rules.dedup();
    for rule in read_rules {
        let escaped = escape_sbpl(&rule.path)?;
        let action = if rule.allow { "allow" } else { "deny" };
        rules.push_str(&format!(
            "({action} file-read* (subpath \"{escaped}\") (literal \"{escaped}\"))\n"
        ));
    }

    let mut write_rules = Vec::new();
    for raw in &policy.allow_write {
        for expanded in expand_path(raw)? {
            write_rules.push(PathRule {
                path: expanded,
                allow: true,
            });
        }
    }
    for raw in &policy.deny_write {
        for expanded in expand_path(raw)? {
            write_rules.push(PathRule {
                path: expanded,
                allow: false,
            });
        }
    }
    write_rules.sort_by(|a, b| {
        a.path
            .len()
            .cmp(&b.path.len())
            .then_with(|| b.allow.cmp(&a.allow))
            .then_with(|| a.path.cmp(&b.path))
    });
    write_rules.dedup();
    for rule in write_rules {
        let escaped = escape_sbpl(&rule.path)?;
        let action = if rule.allow { "allow" } else { "deny" };
        rules.push_str(&format!(
            "({action} file-write* (subpath \"{escaped}\") (literal \"{escaped}\"))\n"
        ));
    }

    rules.push_str("(deny network*)\n");
    if let Some(port) = proxy_port {
        rules.push_str(&format!(
            "(allow network-outbound (remote tcp \"localhost:{port}\"))\n"
        ));
    }
    for raw in &policy.allow_unix_sockets {
        for expanded in expand_path(raw)? {
            let escaped = escape_sbpl(&expanded)?;
            rules.push_str(&format!(
                "(allow network-outbound (remote unix-socket (literal \"{escaped}\")))\n"
            ));
        }
    }
    if !policy.allow_apple_events {
        rules.push_str("(deny appleevent-send)\n");
    }
    Ok(rules)
}

fn expand_path(raw: &str) -> Result<Vec<String>, String> {
    let mut paths = BTreeSet::new();
    paths.insert(raw.to_string());
    if let Ok(canonical) = fs::canonicalize(raw) {
        if let Some(s) = canonical.to_str() {
            paths.insert(s.to_string());
        }
    }
    Ok(paths.into_iter().collect())
}

fn ancestor_dirs(path: &Path) -> Vec<String> {
    let mut ancestors = Vec::new();
    let mut current: Option<&Path> = path.parent();
    while let Some(dir) = current {
        if dir != Path::new("/") {
            if let Some(s) = dir.to_str() {
                if !s.is_empty() {
                    ancestors.push(s.to_string());
                }
            }
        }
        current = dir.parent();
    }
    ancestors.reverse();
    ancestors
}

fn escape_sbpl(value: &str) -> Result<String, String> {
    if value.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
        return Err("invalid control character in path".to_string());
    }
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    Ok(out)
}

#[allow(dead_code)]
fn _canonical_or_raw(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
