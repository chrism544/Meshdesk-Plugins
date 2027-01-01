//! The endpoint model and its `endpoints.json` file.

use nodeterm_plugin_wire::ReasonId;
use serde::{Deserialize, Serialize};
use std::io;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// The most endpoints one file may hold.
pub const MAX_ENDPOINTS: usize = 64;

/// Build a reason ID from one of this helper's fixed reason strings.
pub fn reason(id: &str) -> ReasonId {
    ReasonId::new(id).expect("fixed reason IDs are valid")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub id: Uuid,
    pub generation: Uuid,
    pub name: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointFile {
    pub schema: u32,
    pub endpoints: Vec<Endpoint>,
}

impl Default for EndpointFile {
    fn default() -> Self {
        EndpointFile {
            schema: 1,
            endpoints: Vec::new(),
        }
    }
}

impl EndpointFile {
    /// A missing file is empty. A corrupt file is renamed to
    /// `<name>.corrupt-<unix ms>` and loads empty.
    pub fn load(path: &Path) -> io::Result<EndpointFile> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(EndpointFile::default()),
            Err(e) => return Err(e),
        };
        match serde_json::from_slice::<EndpointFile>(&bytes) {
            Ok(f) => Ok(f),
            Err(_) => {
                let ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis());
                let mut aside = path.as_os_str().to_owned();
                aside.push(format!(".corrupt-{ms}"));
                std::fs::rename(path, PathBuf::from(aside))?;
                Ok(EndpointFile::default())
            }
        }
    }

    /// Write to a temporary file beside `path`, then rename over it.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)
    }

    /// Validate and add an endpoint. `invalid-endpoint` for bad input;
    /// `duplicate-endpoint` when an endpoint already has this name (ignoring
    /// case) or this host and port (host ignoring case and one trailing dot);
    /// `endpoint-limit` when the file already holds [`MAX_ENDPOINTS`].
    pub fn add(&mut self, name: &str, address: &str) -> Result<Endpoint, ReasonId> {
        let (name, host, port) = validate(name, address)?;
        let duplicate = self.endpoints.iter().any(|e| {
            e.name.trim().to_lowercase() == name.to_lowercase()
                || (e.port == port && same_host(&e.host, &host))
        });
        if duplicate {
            return Err(reason("duplicate-endpoint"));
        }
        if self.endpoints.len() >= MAX_ENDPOINTS {
            return Err(reason("endpoint-limit"));
        }
        let ep = Endpoint {
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            name,
            host,
            port,
        };
        self.endpoints.push(ep.clone());
        Ok(ep)
    }
}

/// Host names compared as DNS does: ignoring ASCII case and one trailing dot.
/// Endpoints saved by 1.0.0 may still hold a host with its trailing dot.
fn same_host(a: &str, b: &str) -> bool {
    let bare = |h: &str| h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase();
    bare(a) == bare(b)
}

/// Validate add-endpoint input. `address` is `host:port`; an IPv6 literal must
/// be bracketed (`[::1]:22`). Returns `(name, host, port)` with the brackets
/// stripped and surrounding whitespace trimmed. One trailing dot on a host
/// name (`gateway.`, a fully qualified name) is dropped; the name is kept as
/// typed apart from the whitespace.
pub fn validate(name: &str, address: &str) -> Result<(String, String, u16), ReasonId> {
    let bad = || reason("invalid-endpoint");
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(bad());
    }
    let address = address.trim();
    let (host, port) = if let Some(rest) = address.strip_prefix('[') {
        let (h, tail) = rest.split_once(']').ok_or_else(bad)?;
        let port = tail.strip_prefix(':').ok_or_else(bad)?;
        h.parse::<Ipv6Addr>().map_err(|_| bad())?;
        (h, port)
    } else {
        let (h, port) = address.rsplit_once(':').ok_or_else(bad)?;
        if h.contains(':') {
            return Err(bad());
        }
        let h = h.strip_suffix('.').unwrap_or(h);
        let name_ok = !h.is_empty()
            && h.len() <= 253
            && h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
        if !name_ok {
            return Err(bad());
        }
        (h, port)
    };
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let port: u16 = port.parse().map_err(|_| bad())?;
    if port == 0 {
        return Err(bad());
    }
    Ok((name.to_owned(), host.to_owned(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("eh-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn validate_accepts_and_rejects() {
        let long_host = format!("{}:22", "a".repeat(254));
        let max_host = format!("{}:22", "a".repeat(253));
        let bad = [
            ("web", "a b:22"),
            ("web", long_host.as_str()),
            ("web", "host:0"),
            ("web", "host:65536"),
            ("web", "host:x"),
            ("web", "host:"),
            ("web", "host"),
            ("web", ":22"),
            ("web", "::1:22"),
            ("web", "[::1]"),
            ("web", "[::1:22"),
            ("web", "[nope]:22"),
            ("web", "[10.0.0.1]:22"),
            ("web", "host:+22"),
            ("", "host:22"),
            ("   ", "host:22"),
            ("a\nb", "host:22"),
        ];
        let long_name = "n".repeat(65);
        for (n, a) in bad {
            assert_eq!(
                validate(n, a),
                Err(reason("invalid-endpoint")),
                "{n:?} {a:?}"
            );
        }
        assert_eq!(
            validate(&long_name, "host:22"),
            Err(reason("invalid-endpoint"))
        );
        let ok = |h: &str, p: u16| ("web".to_owned(), h.to_owned(), p);
        assert_eq!(validate(" web ", " host:22 "), Ok(ok("host", 22)));
        assert_eq!(validate("web", "10.0.0.1:443"), Ok(ok("10.0.0.1", 443)));
        assert_eq!(validate("web", "[::1]:22"), Ok(ok("::1", 22)));
        assert_eq!(validate("web", "host:65535"), Ok(ok("host", 65535)));
        assert_eq!(validate("web", &max_host), Ok(ok(&"a".repeat(253), 22)));
        assert!(validate(&"n".repeat(64), "host:1").is_ok());
    }

    #[test]
    fn validate_drops_one_trailing_dot_from_the_host_only() {
        let ok = |n: &str, h: &str, p: u16| (n.to_owned(), h.to_owned(), p);
        assert_eq!(
            validate("gateway.", "gateway.:443"),
            Ok(ok("gateway.", "gateway", 443))
        );
        assert_eq!(
            validate(" gw. ", " example.com.:22 "),
            Ok(ok("gw.", "example.com", 22))
        );
        assert_eq!(validate("web", "a..:22"), Ok(ok("web", "a.", 22)));
        assert_eq!(validate("web", ".:22"), Err(reason("invalid-endpoint")));
        let max_host = format!("{}.:22", "a".repeat(253));
        assert_eq!(
            validate("web", &max_host),
            Ok(ok("web", &"a".repeat(253), 22))
        );
    }

    #[test]
    fn duplicate_name_or_address_is_refused() {
        let dup = Err(reason("duplicate-endpoint"));
        let mut f = EndpointFile::default();
        f.add("Gateway", "gateway:443").unwrap();
        f.add("lo", "[::1]:22").unwrap();
        // Same name, ignoring case and surrounding whitespace.
        assert_eq!(f.add("gateway", "other:1"), dup);
        assert_eq!(f.add("  GATEWAY ", "other:1"), dup);
        // Same host and port, ignoring host case and one trailing dot.
        assert_eq!(f.add("gw2", "GATEWAY:443"), dup);
        assert_eq!(f.add("gw2", "gateway.:443"), dup);
        assert_eq!(f.add("lo2", "[::1]:22"), dup);
        assert_eq!(f.endpoints.len(), 2);
        // A different port, or a name differing beyond case, is a new endpoint.
        f.add("gw-ssh", "gateway:22").unwrap();
        f.add("Gateway.", "gateway:80").unwrap();
        assert_eq!(f.endpoints.len(), 4);
        // Invalid input is reported as invalid, not as a duplicate.
        assert_eq!(f.add("Gateway", "bad"), Err(reason("invalid-endpoint")));
    }

    #[test]
    fn duplicate_check_covers_hosts_saved_with_a_trailing_dot() {
        // 1.0.0 stored hosts as typed, so a saved host may end in a dot.
        let id = Uuid::new_v4();
        let mut f = EndpointFile {
            schema: 1,
            endpoints: vec![Endpoint {
                id,
                generation: id,
                name: " old ".into(),
                host: "Gateway.".into(),
                port: 443,
            }],
        };
        assert_eq!(
            f.add("new", "gateway:443"),
            Err(reason("duplicate-endpoint"))
        );
        assert_eq!(f.add("OLD", "x:1"), Err(reason("duplicate-endpoint")));
    }

    #[test]
    fn duplicate_is_refused_before_the_limit() {
        let mut f = EndpointFile::default();
        for i in 0..MAX_ENDPOINTS {
            f.add(&format!("e{i}"), &format!("host:{}", i + 1)).unwrap();
        }
        assert_eq!(f.add("e0", "new:1"), Err(reason("duplicate-endpoint")));
    }

    #[test]
    fn endpoint_limit_on_65th() {
        let mut f = EndpointFile::default();
        for i in 0..MAX_ENDPOINTS {
            f.add(&format!("e{i}"), &format!("host:{}", i + 1)).unwrap();
        }
        assert_eq!(f.add("one-more", "host:999"), Err(reason("endpoint-limit")));
        assert_eq!(f.endpoints.len(), 64);
        assert_eq!(f.add("", "host:22"), Err(reason("invalid-endpoint")));
    }

    #[test]
    fn endpoints_file_round_trips() {
        let d = dir();
        let p = d.join("endpoints.json");
        assert_eq!(EndpointFile::load(&p).unwrap(), EndpointFile::default());
        let mut f = EndpointFile::default();
        f.add("web", "example.com:443").unwrap();
        f.add("lo", "[::1]:22").unwrap();
        f.save(&p).unwrap();
        assert!(!d.join("endpoints.json.tmp").exists());
        assert_eq!(EndpointFile::load(&p).unwrap(), f);
        f.add("again", "10.0.0.1:80").unwrap();
        f.save(&p).unwrap();
        assert_eq!(EndpointFile::load(&p).unwrap(), f);
    }

    #[test]
    fn endpoints_file_with_extra_fields_loads() {
        let d = dir();
        let p = d.join("endpoints.json");
        let id = Uuid::new_v4();
        let text = format!(
            r#"{{"schema":1,"future":true,"endpoints":[{{"id":"{id}","generation":"{id}","name":"a","host":"h","port":1,"extra":[1]}}]}}"#
        );
        std::fs::write(&p, text).unwrap();
        let f = EndpointFile::load(&p).unwrap();
        assert_eq!(f.endpoints.len(), 1);
        assert_eq!(f.endpoints[0].port, 1);
    }

    #[test]
    fn corrupt_endpoints_file_is_kept_aside() {
        let d = dir();
        let p = d.join("endpoints.json");
        std::fs::write(&p, b"{not json").unwrap();
        assert_eq!(EndpointFile::load(&p).unwrap(), EndpointFile::default());
        assert!(!p.exists());
        let kept: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("endpoints.json.corrupt-"))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(d.join(&kept[0])).unwrap(), b"{not json");
    }
}
