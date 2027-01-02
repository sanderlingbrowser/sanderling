//! Lines like "candidate:1 1 udp 2130706431 192.0.2.1 5000 typ host".

use std::fmt;
use std::net::IpAddr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateKind {
    Host,
    ServerReflexive,
    PeerReflexive,
    Relayed,
}

impl CandidateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CandidateKind::Host => "host",
            CandidateKind::ServerReflexive => "srflx",
            CandidateKind::PeerReflexive => "prflx",
            CandidateKind::Relayed => "relay",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Ip(IpAddr),
    /// Ends in ".local", or is a name that we do not ask for.
    Name(String),
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Place::Ip(ip) => ip.fmt(f),
            Place::Name(name) => name.fmt(f),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub foundation: String,
    pub component: u16,
    pub is_udp: bool,
    pub priority: u32,
    pub place: Place,
    pub port: u16,
    pub kind: CandidateKind,
    pub ufrag: Option<String>,
}

impl Candidate {
    pub fn parse(line: &str) -> Option<Candidate> {
        if line.len() > 1024 {
            return None;
        }
        let mut words = line.strip_prefix("candidate:")?.split_ascii_whitespace();
        let foundation = words.next()?.to_owned();
        let component = words.next()?.parse().ok()?;
        let protocol = words.next()?;
        let priority = words.next()?.parse().ok()?;
        let place = words.next()?;
        let place = match place.parse::<IpAddr>() {
            Ok(ip) => Place::Ip(ip.to_canonical()),
            Err(_) => Place::Name(place.to_owned()),
        };
        let port = words.next()?.parse().ok()?;
        let kind = match (words.next()?, words.next()?) {
            ("typ", "host") => CandidateKind::Host,
            ("typ", "srflx") => CandidateKind::ServerReflexive,
            ("typ", "prflx") => CandidateKind::PeerReflexive,
            ("typ", "relay") => CandidateKind::Relayed,
            _ => return None,
        };
        let mut ufrag = None;
        while let (Some(name), Some(value)) = (words.next(), words.next()) {
            if name == "ufrag" {
                ufrag = Some(value.to_owned());
            }
        }
        let is_udp = protocol.eq_ignore_ascii_case("udp");
        Some(Candidate {
            foundation,
            component,
            is_udp,
            priority,
            place,
            port,
            kind,
            ufrag,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_read() {
        let line = "candidate:842 1 UDP 16777215 a-b.local 5000 typ srflx raddr 0.0.0.0 rport 0 generation 0 ufrag EEtu network-cost 999";
        let read = Candidate::parse(line).unwrap();
        assert_eq!(read.place, Place::Name("a-b.local".to_owned()));
        assert_eq!(read.ufrag.as_deref(), Some("EEtu"));
        assert!(read.is_udp);
        assert_eq!(read.kind, CandidateKind::ServerReflexive);
        assert!(Candidate::parse("candidate:1 1 udp 1 1.2.3.4 99999 typ host").is_none());
        assert!(Candidate::parse("candidate:1 1 udp 1 1.2.3.4 9").is_none());
        assert!(Candidate::parse("").is_none());
    }
}
