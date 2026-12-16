//! Personal keep/strip choices for pasted web queries. Patterns contain
//! only an authority and path. The only wildcard is a final /*.

use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub(super) fn path(config: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    config
        .filter(|p| p.is_absolute())
        .or_else(|| home.filter(|p| p.is_absolute()).map(|p| p.join(".config")))
        .map(|dir| dir.join("otled/url-rules"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Keep,
    Strip,
}

struct Rule {
    pattern: String,
    choice: Choice,
}

// Only a host and an optional port. In particular, never save credentials.
fn valid_authority(host: &str) -> bool {
    if let Some(ip) = host.strip_prefix('[') {
        return ip
            .strip_suffix(']')
            .is_some_and(|ip| ip.parse::<std::net::Ipv6Addr>().is_ok())
            || host.parse::<std::net::SocketAddrV6>().is_ok();
    }
    let name = match host.split_once(':') {
        Some((name, port))
            if port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok() =>
        {
            name
        }
        Some(_) => return false,
        None => host,
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

pub(super) fn target(address: &str) -> Option<String> {
    let (host, path) = address.split_once('/').unwrap_or((address, ""));
    if !valid_authority(host)
        || path.contains(['?', '#', '\\'])
        || path.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    // Use the same spelling for Unicode from a terminal and a clipboard
    // that already percent-encoded characters outside CP437. Each byte of
    // the resulting pattern occupies one cell in the confirmation prompt.
    let mut result = host.to_ascii_lowercase();
    result.push('/');
    for byte in path.bytes() {
        if byte.is_ascii() {
            result.push(char::from(byte));
        } else {
            write!(result, "%{byte:02X}").unwrap();
        }
    }
    Some(result)
}

pub(super) fn broader(exact: &str) -> Option<String> {
    let (parent, _) = exact.rsplit_once('/')?;
    Some(format!("{parent}/*"))
}

impl Rule {
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        let choice = match fields.next()? {
            "keep" => Choice::Keep,
            "strip" => Choice::Strip,
            _ => return None,
        };
        let pattern = fields.next()?;
        if fields.next().is_some() || pattern.strip_suffix("/*").unwrap_or(pattern).contains('*') {
            return None;
        }
        let pattern = match pattern.strip_suffix("/*") {
            Some(parent) => target(&format!("{parent}/"))? + "*",
            None => target(pattern)?,
        };
        Some(Self { pattern, choice })
    }

    fn specificity(&self, address: &str) -> Option<usize> {
        match self.pattern.strip_suffix('*') {
            Some(prefix) => address.starts_with(prefix).then_some(prefix.len()),
            None => (self.pattern == address).then_some(usize::MAX),
        }
    }
}

#[derive(Default)]
pub(super) struct Rules {
    saved: Vec<Rule>,
    pending: Vec<Rule>,
}

impl Rules {
    pub(super) fn load(path: Option<&Path>) -> io::Result<Self> {
        let mut text = String::new();
        if let Some(path) = path {
            match otl::versions::regular_file(path) {
                Ok(mut file) => {
                    file.read_to_string(&mut text)?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Self::parse(&text)
    }

    fn parse(text: &str) -> io::Result<Self> {
        let mut rules = Self::default();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with('#') {
                rules.saved.push(Rule::parse(line).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid rule on line {}", i + 1),
                    )
                })?);
            }
        }
        Ok(rules)
    }

    pub(super) fn lookup(&self, address: &str) -> Option<Choice> {
        self.saved
            .iter()
            .chain(&self.pending)
            .filter_map(|rule| Some((rule.specificity(address)?, rule.choice)))
            .max_by_key(|(len, _)| *len)
            .map(|(_, choice)| choice)
    }

    pub(super) fn remember(&mut self, pattern: String, choice: Choice) {
        self.pending.push(Rule { pattern, choice });
    }

    /// Only called after a successful paste. Re-read under the directory
    /// lock to retain comments and edits made while the prompt was open.
    pub(super) fn save(&self, path: Option<&Path>) -> io::Result<(usize, Option<PathBuf>)> {
        if self.pending.is_empty() {
            return Ok((0, None));
        }
        let path = path.ok_or_else(|| io::Error::other("no configuration directory"))?;
        let displaced = crate::file::update_config(path, |text| {
            let latest = Self::parse(text)?;
            for rule in &self.pending {
                if let Some(other) = latest
                    .saved
                    .iter()
                    .rev()
                    .find(|r| r.pattern == rule.pattern)
                {
                    if other.choice != rule.choice {
                        return Err(io::Error::other("rule changed during paste"));
                    }
                    continue;
                }
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                let verb = match rule.choice {
                    Choice::Keep => "keep",
                    Choice::Strip => "strip",
                };
                writeln!(text, "{verb} {}", rule.pattern).unwrap();
            }
            Ok(())
        })?;
        Ok((self.pending.len(), displaced))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use Choice::*;

    #[test]
    fn config_falls_back_to_home_only_for_an_unset_or_relative_xdg_path() {
        let home = Some(PathBuf::from("/home/test"));
        assert_eq!(
            path(Some("/etc/user".into()), home.clone()),
            Some("/etc/user/otled/url-rules".into())
        );
        for config in [None, Some("".into()), Some("./config".into())] {
            assert_eq!(
                path(config, home.clone()),
                Some("/home/test/.config/otled/url-rules".into())
            );
        }
        assert_eq!(path(None, Some("here".into())), None);
        assert_eq!(path(None, None), None);
    }

    #[test]
    fn exact_then_longest_path_prefix_on_one_host() {
        let rules = Rules::parse("# shop\nstrip SHOP.example/dp/*\nkeep shop.example/dp/one\nkeep shop.example/dp/info/*\nstrip shop.example/*\n").unwrap();
        let lookup = |s| rules.lookup(&target(s).unwrap());
        assert_eq!(lookup("shop.example/dp/one"), Some(Keep));
        assert_eq!(lookup("SHOP.example/dp/One"), Some(Strip));
        assert_eq!(lookup("shop.example/dp/info/one"), Some(Keep));
        assert_eq!(lookup("shop.example/dp/one/more"), Some(Strip));
        assert_eq!(lookup("shop.example"), Some(Strip));
        for other in [
            "www.shop.example/dp/one",
            "shop.example.evil/dp/one",
            "shop.example:8080/dp/one",
        ] {
            assert_eq!(lookup(other), None);
        }
        let rules = Rules::parse("strip shop.example/dp/*").unwrap();
        for other in ["shop.example/s", "shop.example/dp", "shop.example/dpx/1"] {
            assert_eq!(rules.lookup(other), None);
        }
    }

    #[test]
    fn only_safe_literal_targets_and_an_explicit_final_wildcard() {
        assert_eq!(target("[::1]:8000/Café"), target("[::1]:8000/Caf%C3%A9"));
        assert_eq!(target("[::1]:8000/Café").unwrap(), "[::1]:8000/Caf%C3%A9");
        assert_eq!(broader("shop/dp/item").unwrap(), "shop/dp/*");
        assert_eq!(broader("shop/dp/").unwrap(), "shop/dp/*");
        for invalid in [
            "user:pass@shop/a",
            "shop/a?b",
            "shop/a#x",
            "*.shop/a",
            "https://shop/a",
            "host:abc/page",
            "/local",
            "shop/a b",
        ] {
            assert_eq!(target(invalid), None, "{invalid}");
        }
        for invalid in [
            "strip shop/dp*",
            "keep shop/*/abc",
            "keep shop?q",
            "strip https://a/b",
            "keep shop/a b",
            "allow shop/a",
        ] {
            assert!(Rules::parse(invalid).is_err(), "{invalid}");
        }
    }
}
