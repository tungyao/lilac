//! OpenSSH client config importer (`~/.ssh/config`).

use std::collections::HashSet;
use std::path::PathBuf;

use crate::types::{ImportSource, ImportedHost, ImportedProtocol};
use crate::util::{
    expand_tilde_path, first_ssh_value, split_ssh_keyword, split_ssh_tokens, strip_bom,
    strip_ssh_comment,
};

#[derive(Default)]
struct HostBlock {
    aliases: Vec<String>,
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    key_path: Option<PathBuf>,
    jump_host: Option<String>,
    warnings: Vec<String>,
}

/// Parse an OpenSSH client configuration into [`ImportedHost`] entries.
///
/// Each concrete alias in a `Host` block produces one host. Blocks whose
/// patterns contain `*`, `?`, or `!` are treated as defaults and skipped.
/// `HostName`, `User`, `Port`, `IdentityFile`, `ProxyJump`, `ProxyCommand`,
/// and `Include` are handled (see module docs / warnings for unsupported
/// directives). Duplicate aliases are skipped.
pub fn parse_openssh_config(text: &str) -> Vec<ImportedHost> {
    let text = strip_bom(text);
    let mut hosts: Vec<ImportedHost> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut current: Option<HostBlock> = None;
    let mut in_match = false;
    let mut global_warnings: Vec<String> = Vec::new();

    for raw_line in text.lines() {
        let line = strip_ssh_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((keyword, rest)) = split_ssh_keyword(line) else {
            continue;
        };
        let kw = keyword.to_ascii_lowercase();

        if kw == "host" {
            flush_block(&mut current, &mut hosts, &mut seen, &global_warnings);
            in_match = false;
            let aliases = split_ssh_tokens(rest)
                .into_iter()
                .filter(|a| {
                    !a.is_empty()
                        && !a.contains('*')
                        && !a.contains('?')
                        && !a.contains('!')
                        && !a.starts_with('^')
                })
                .collect();
            current = Some(HostBlock {
                aliases,
                ..HostBlock::default()
            });
            continue;
        }
        if kw == "match" {
            flush_block(&mut current, &mut hosts, &mut seen, &global_warnings);
            current = None;
            in_match = true;
            continue;
        }

        let Some(block) = current.as_mut() else {
            // Global directives (before the first Host) can still contain
            // unsupported Include/ProxyCommand directives worth warning about.
            if !in_match {
                match kw.as_str() {
                    "proxycommand" => global_warnings.push(
                        "ProxyCommand is not supported and was ignored".to_string(),
                    ),
                    "include" => global_warnings.push(
                        "Include directive is not supported; included configuration was not imported"
                            .to_string(),
                    ),
                    _ => {}
                }
            }
            continue;
        };
        if block.aliases.is_empty() {
            continue;
        }

        match kw.as_str() {
            "hostname" => {
                if let Some(value) = first_ssh_value(rest)
                    && !value.is_empty()
                {
                    block.hostname = Some(value);
                }
            }
            "user" => {
                if let Some(value) = first_ssh_value(rest)
                    && !value.is_empty()
                {
                    block.user = Some(value);
                }
            }
            "port" => {
                if let Some(value) = first_ssh_value(rest) {
                    match value.parse::<u16>() {
                        Ok(port) if port != 0 => block.port = Some(port),
                        _ => block
                            .warnings
                            .push(format!("Invalid Port '{value}'; defaulted to port 22")),
                    }
                }
            }
            "identityfile" => {
                if let Some(value) = first_ssh_value(rest)
                    && !value.is_empty()
                {
                    if block.key_path.is_some() {
                        block.warnings.push(
                            "Multiple IdentityFile entries found; only the first was imported"
                                .to_string(),
                        );
                    } else {
                        block.key_path = Some(expand_tilde_path(&value));
                    }
                }
            }
            "proxyjump" => {
                if let Some(value) = first_ssh_value(rest) {
                    let value = value.trim();
                    if !value.is_empty() && !value.eq_ignore_ascii_case("none") {
                        let hops: Vec<&str> = value
                            .split(',')
                            .map(str::trim)
                            .filter(|h| !h.is_empty())
                            .collect();
                        if let Some(first) = hops.first() {
                            block.jump_host = Some((*first).to_string());
                            if hops.len() > 1 {
                                block.warnings.push(format!(
                                    "ProxyJump has {} hops; only the first hop '{first}' was imported",
                                    hops.len()
                                ));
                            }
                        }
                    }
                }
            }
            "proxycommand" => {
                block
                    .warnings
                    .push("ProxyCommand is not supported and was ignored".to_string());
            }
            "include" => {
                block.warnings.push(
                    "Include directive is not supported; included configuration was not imported"
                        .to_string(),
                );
            }
            _ => {}
        }
    }

    flush_block(&mut current, &mut hosts, &mut seen, &global_warnings);
    hosts
}

fn flush_block(
    block: &mut Option<HostBlock>,
    hosts: &mut Vec<ImportedHost>,
    seen: &mut HashSet<String>,
    global_warnings: &[String],
) {
    let Some(block) = block.take() else {
        return;
    };
    let mut warnings = global_warnings.to_vec();
    warnings.extend(block.warnings.iter().cloned());
    for alias in block.aliases {
        let dedupe_key = alias.to_ascii_lowercase();
        if !seen.insert(dedupe_key) {
            continue;
        }
        let raw_address = block.hostname.clone().unwrap_or_else(|| alias.clone());
        let address = raw_address.replace("%h", &alias);
        hosts.push(ImportedHost {
            name: alias,
            protocol: ImportedProtocol::Ssh,
            address,
            port: block.port.unwrap_or(22),
            username: block.user.clone(),
            group_path: Vec::new(),
            key_path: block.key_path.clone(),
            proxy: None,
            jump_host: block.jump_host.clone(),
            source: ImportSource::OpenSsh,
            warnings: warnings.clone(),
            host_key: None,
        });
    }
}
