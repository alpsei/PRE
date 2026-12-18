//! Where the local model lives, and the rule that keeps it local (ADL-0017).
//!
//! Only plain `http://` is spoken (the approved stack has no TLS and no HTTP crate), which is what
//! Ollama, LM Studio and llama.cpp offer on `127.0.0.1` anyway. By default only loopback addresses
//! are accepted; a remote host needs `allow_remote`, and then still only plain `http://`.

use std::net::{IpAddr, Ipv6Addr, SocketAddr, ToSocketAddrs};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// As written, without brackets (`::1`, `localhost`, `10.0.0.5`).
    pub host: String,
    pub port: u16,
    /// Path prefix without a trailing slash (`/v1`), or empty.
    pub base_path: String,
    pub loopback: bool,
}

fn is_loopback_name(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback(),
        Err(_) => false,
    }
}

/// Splits `host[:port]`, where an IPv6 literal is written `[::1]:port`.
fn split_authority(auth: &str) -> Result<(String, Option<u16>), String> {
    let bad_port = |p: &str| p.parse::<u16>().ok().filter(|p| *p != 0).ok_or_else(|| format!("{p:?} is not a valid port"));
    if let Some(rest) = auth.strip_prefix('[') {
        let (ip, after) = rest.split_once(']').ok_or("the IPv6 address is missing its closing ]")?;
        ip.parse::<Ipv6Addr>().map_err(|_| format!("{ip:?} is not a valid IPv6 address"))?;
        return match after {
            "" => Ok((ip.to_string(), None)),
            _ => Ok((ip.to_string(), Some(bad_port(after.strip_prefix(':').ok_or("unexpected text after the IPv6 address")?)?))),
        };
    }
    match auth.rsplit_once(':') {
        Some((h, p)) => Ok((h.to_string(), Some(bad_port(p)?))),
        None => Ok((auth.to_string(), None)),
    }
}

/// Parses and vets `base_url`. `allow_remote` is the explicit opt-in for non-loopback hosts.
pub fn parse(base_url: &str, allow_remote: bool) -> Result<Endpoint, String> {
    let url = base_url.trim();
    if url.is_empty() {
        return Err("The server address is empty".into());
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return Err("The server address contains spaces or control characters".into());
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Err("https:// is not supported (no TLS in this app). Use the plain http:// address of your local model server".into());
    }
    let Some(rest) = lower.strip_prefix("http://").map(|_| &url[7..]) else {
        return Err("The server address must start with http://".into());
    };
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if auth.is_empty() {
        return Err("The server address has no host".into());
    }
    // `http://localhost@evil.example/` would otherwise read as host `localhost`.
    if auth.contains('@') {
        return Err("User information in the server address is not allowed".into());
    }
    if path.contains(['?', '#']) || path.split('/').any(|s| s == ".." || s == ".") {
        return Err("The server address must be a plain path (no query, fragment or dot segments)".into());
    }
    let (host, port) = split_authority(auth)?;
    if host.is_empty() {
        return Err("The server address has no host".into());
    }
    let loopback = is_loopback_name(&host);
    if !loopback && !allow_remote {
        return Err(format!(
            "{host} is not a local address. The agent only talks to 127.0.0.1, localhost or ::1 unless remote servers are allowed explicitly"
        ));
    }
    Ok(Endpoint { host, port: port.unwrap_or(80), base_path: path.trim_end_matches('/').to_string(), loopback })
}

impl Endpoint {
    /// `Host:` header value.
    pub fn host_header(&self) -> String {
        let h = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == 80 { h } else { format!("{h}:{}", self.port) }
    }

    /// Addresses to connect to. A local endpoint must resolve to loopback only, so a tampered hosts
    /// file or DNS answer cannot turn `localhost` into a remote machine.
    pub fn resolve(&self) -> Result<Vec<SocketAddr>, String> {
        let ip_literal = self.host.parse::<IpAddr>().ok();
        let addrs: Vec<SocketAddr> = match ip_literal {
            Some(ip) => vec![SocketAddr::new(ip, self.port)],
            None => (self.host.as_str(), self.port).to_socket_addrs().map_err(|e| format!("cannot resolve {}: {e}", self.host))?.collect(),
        };
        let kept = filter_addrs(addrs, self.loopback);
        if kept.is_empty() {
            return Err(format!("{} did not resolve to a loopback address", self.host));
        }
        Ok(kept)
    }
}

/// For a local endpoint only loopback addresses survive.
pub fn filter_addrs(addrs: Vec<SocketAddr>, local_only: bool) -> Vec<SocketAddr> {
    addrs.into_iter().filter(|a| !local_only || a.ip().is_loopback()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_addresses_are_accepted_with_their_port_and_path() {
        let e = parse("http://127.0.0.1:11434/v1", false).unwrap();
        assert_eq!((e.host.as_str(), e.port, e.base_path.as_str(), e.loopback), ("127.0.0.1", 11434, "/v1", true));
        assert_eq!(parse("http://localhost:1234/v1/", false).unwrap().base_path, "/v1");
        assert_eq!(parse("HTTP://LocalHost", false).unwrap().port, 80);
        let v6 = parse("http://[::1]:8080/v1", false).unwrap();
        assert_eq!((v6.host.as_str(), v6.port, v6.host_header().as_str()), ("::1", 8080, "[::1]:8080"));
        assert!(parse("http://127.5.5.5:9/v1", false).is_ok(), "all of 127.0.0.0/8 is loopback");
    }

    #[test]
    fn anything_that_is_not_loopback_is_refused_by_default() {
        for url in [
            "http://192.168.1.20:11434/v1",
            "http://example.com/v1",
            "http://10.0.0.5",
            "http://localhost.evil.com/v1",
            "http://127.0.0.1.evil.com/v1",
            "http://0.0.0.0:11434/v1",
            "http://[::ffff:127.0.0.1]:80/v1",
            "http://[2001:db8::1]/v1",
            "http://localhost@evil.example/v1",
            "http://127.0.0.1@evil.example/v1",
            "http://evil.example:80@127.0.0.1/v1",
        ] {
            assert!(parse(url, false).is_err(), "{url}");
        }
        assert!(parse("http://192.168.1.20:11434/v1", false).unwrap_err().contains("not a local address"));
    }

    #[test]
    fn a_remote_host_needs_the_explicit_switch_and_is_still_plain_http() {
        let e = parse("http://192.168.1.20:11434/v1", true).unwrap();
        assert!(!e.loopback);
        assert!(parse("https://127.0.0.1:11434/v1", true).unwrap_err().contains("TLS"));
        assert!(parse("https://api.example.com/v1", true).is_err());
    }

    #[test]
    fn malformed_addresses_are_rejected_not_guessed() {
        for url in ["", "   ", "127.0.0.1:11434", "ftp://127.0.0.1", "http://", "http:///v1", "http://127.0.0.1:0/v1", "http://127.0.0.1:99999/v1", "http://127.0.0.1:abc/v1", "http://[::1/v1", "http://127.0.0.1/v1?x=1", "http://127.0.0.1/v1#f", "http://127.0.0.1/../v1", "http://127.0.0.1/a b", "http://127.0.0.1\\v1", "http://127.0.0.1/v1\r\nX: y"] {
            assert!(parse(url, false).is_err(), "{url:?}");
        }
    }

    #[test]
    fn a_local_name_that_resolves_elsewhere_is_not_followed() {
        let remote: SocketAddr = "203.0.113.9:80".parse().unwrap();
        let local: SocketAddr = "127.0.0.1:80".parse().unwrap();
        let v6: SocketAddr = "[::1]:80".parse().unwrap();
        assert_eq!(filter_addrs(vec![remote, local, v6], true), vec![local, v6]);
        assert!(filter_addrs(vec![remote], true).is_empty());
        assert_eq!(filter_addrs(vec![remote, local], false).len(), 2);
        // A literal loopback IP resolves without DNS.
        assert_eq!(parse("http://127.0.0.1:5", false).unwrap().resolve().unwrap(), vec!["127.0.0.1:5".parse().unwrap()]);
    }
}
