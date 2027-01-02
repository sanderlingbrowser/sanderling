//! The addresses of STUN and TURN servers (RFC 7064 and 7065).

use crate::types::{Error, ErrorKind, IceServer};

/// More only make it slow. Some sites give long lists.
const MOST: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Udp,
    Tcp,
    Tls,
}

impl Way {
    pub fn as_str(self) -> &'static str {
        match self {
            Way::Udp => "udp",
            Way::Tcp => "tcp",
            Way::Tls => "tls",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub url: String,
    pub host: String,
    pub port: u16,
    pub way: Way,
    /// Name and password. Without them it is a STUN server.
    pub login: Option<(String, String)>,
}

pub fn read(servers: &[IceServer]) -> Result<Vec<Server>, Error> {
    let mut all = Vec::new();
    for server in servers {
        if server.urls.is_empty() {
            return Err(Error::new(ErrorKind::Syntax, "a server has no urls"));
        }
        for url in &server.urls {
            let wrong = || {
                Error::new(
                    ErrorKind::Syntax,
                    format!("\"{url}\" is not the address of a server"),
                )
            };
            let (scheme, rest) = url.split_once(':').ok_or_else(wrong)?;
            let (is_turn, is_secure) = match scheme.to_ascii_lowercase().as_str() {
                "stun" => (false, false),
                "stuns" => (false, true),
                "turn" => (true, false),
                "turns" => (true, true),
                _ => return Err(wrong()),
            };
            let (address, transport) = match rest.split_once('?') {
                Some((address, query)) if is_turn => {
                    let transport = query.strip_prefix("transport=").ok_or_else(wrong)?;
                    (address, Some(transport.to_ascii_lowercase()))
                }
                Some(_) => return Err(wrong()),
                None => (rest, None),
            };
            let (host, port) = split(address).ok_or_else(wrong)?;
            let login = match (&server.username, &server.credential) {
                (Some(name), Some(password)) if is_turn => {
                    if name.len() > 512 || password.len() > 1024 {
                        return Err(Error::new(
                            ErrorKind::InvalidAccess,
                            "the username is too long",
                        ));
                    }
                    Some((name.clone(), password.clone()))
                }
                _ if is_turn => {
                    let message = "a TURN server needs a username and a credential";
                    return Err(Error::new(ErrorKind::InvalidAccess, message));
                }
                _ => None,
            };
            let way = match (is_secure, transport.as_deref()) {
                (false, None | Some("udp")) => Way::Udp,
                (false, Some("tcp")) => Way::Tcp,
                (true, None | Some("tcp")) => Way::Tls,
                // DTLS to a server, which no browser does.
                (true, Some("udp")) => continue,
                _ => return Err(wrong()),
            };
            // STUN over TLS tells us nothing about UDP.
            if is_turn || !is_secure {
                let port = port.unwrap_or(if is_secure { 5349 } else { 3478 });
                let new = Server {
                    url: url.clone(),
                    host,
                    port,
                    way,
                    login,
                };
                if all.len() < MOST && !all.contains(&new) {
                    all.push(new);
                }
            }
        }
    }
    Ok(all)
}

fn split(address: &str) -> Option<(String, Option<u16>)> {
    let (host, port) = match address.strip_prefix('[') {
        Some(rest) => {
            let (host, rest) = rest.split_once(']')?;
            host.parse::<std::net::Ipv6Addr>().ok()?;
            match rest {
                "" => (host, None),
                _ => (host, Some(rest.strip_prefix(':')?)),
            }
        }
        None => match address.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (address, None),
        },
    };
    let is_name = |byte: u8| byte.is_ascii_alphanumeric() || b"-._:".contains(&byte);
    if host.is_empty() || host.len() > 253 || !host.bytes().all(is_name) {
        return None;
    }
    let port = match port {
        Some(port) => Some(port.parse().ok().filter(|port| *port != 0)?),
        None => None,
    };
    Some((host.to_owned(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(url: &str) -> Result<Vec<Server>, ErrorKind> {
        let server = IceServer {
            urls: vec![url.to_owned()],
            username: Some("me".to_owned()),
            credential: Some("x".to_owned()),
        };
        read(&[server]).map_err(|error| error.kind)
    }

    #[test]
    fn addresses_are_read() {
        let read = |url| {
            let server = one(url).unwrap().remove(0);
            (server.host, server.port, server.way, server.login.is_some())
        };
        assert_eq!(
            read("stun:a.example"),
            ("a.example".into(), 3478, Way::Udp, false)
        );
        assert_eq!(
            read("turn:1.2.3.4:80?transport=tcp"),
            ("1.2.3.4".into(), 80, Way::Tcp, true)
        );
        assert_eq!(
            read("turns:a.example"),
            ("a.example".into(), 5349, Way::Tls, true)
        );
        assert_eq!(
            read("TURN:[2001:db8::1]:5"),
            ("2001:db8::1".into(), 5, Way::Udp, true)
        );
        assert_eq!(one("turns:a.example?transport=udp"), Ok(Vec::new()));
        for wrong in [
            "",
            "a.example",
            "http://a",
            "stun:",
            "stun:a:x",
            "stun:a:70000",
            "stun:a?transport=udp",
            "turn:a?x",
            "stun://a",
            "stun:[::1",
            "turn:a?transport=x",
        ] {
            assert_eq!(one(wrong), Err(ErrorKind::Syntax), "{wrong}");
        }
    }

    #[test]
    fn relays_need_a_password() {
        let server = IceServer {
            urls: vec!["turn:a".to_owned()],
            ..IceServer::default()
        };
        assert_eq!(read(&[server]).unwrap_err().kind, ErrorKind::InvalidAccess);
        assert_eq!(
            read(&[IceServer::default()]).unwrap_err().kind,
            ErrorKind::Syntax
        );
    }
}
