//! Names in place of addresses in the user's network (draft-ietf-mmusic-mdns-ice-candidates).
//!
//! A page that may not use the camera only gets to know a random name like
//! "0b3c...-....local" for this computer. The other side, if it is in the same network, asks
//! everybody in it by multicast DNS (RFC 6762) who that is, and we answer. We answer for no other
//! names, and ask for no others.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};

use crate::session::name;

pub const PORT: u16 = 5353;
pub const GROUP: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), PORT));
const LIFE: u32 = 120;
const LONGEST: usize = 9000;

const A: u16 = 1;
const AAAA: u16 = 28;
const ANY: u16 = 255;
const IN: u16 = 1;
/// In a question: answer only me. In an answer: forget others.
const TOP: u16 = 0x8000;

pub fn new_name() -> String {
    name() + ".local"
}

/// A UUID with ".local", which is what all browsers use. Other names are for other devices, and
/// pages have no business with them.
pub fn is_name(name: &str) -> bool {
    let Some(id) = name.strip_suffix(".local") else {
        return false;
    };
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

pub fn question(name: &str) -> Vec<u8> {
    let mut bytes = vec![0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0];
    for kind in [A, AAAA] {
        write_name(&mut bytes, name);
        bytes.extend(kind.to_be_bytes());
        bytes.extend(IN.to_be_bytes());
    }
    bytes
}

fn write_name(bytes: &mut Vec<u8>, name: &str) {
    for label in name.split('.') {
        bytes.push(label.len() as u8);
        bytes.extend(label.as_bytes());
    }
    bytes.push(0);
}

#[derive(Debug, PartialEq, Eq)]
pub enum Read {
    Questions { id: u16, asked: Vec<Question> },
    Answers(Vec<(String, IpAddr)>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Question {
    pub name: String,
    v4: bool,
    v6: bool,
    pub only_me: bool,
}

pub fn read(bytes: &[u8]) -> Option<Read> {
    let header = bytes
        .first_chunk::<12>()
        .filter(|_| bytes.len() <= LONGEST)?;
    let number = |at: usize| u16::from_be_bytes([header[at], header[at + 1]]);
    let (id, flags, questions) = (number(0), number(2), number(4));
    if flags & 0x7800 != 0 {
        return None;
    }
    let mut at = 12;
    if flags & 0x8000 == 0 {
        let mut asked = Vec::new();
        for _ in 0..questions.min(64) {
            let name = read_name(bytes, &mut at)?;
            let kind = read_u16(bytes, &mut at)?;
            let class = read_u16(bytes, &mut at)?;
            if is_name(&name) && class & !TOP == IN {
                asked.push(Question {
                    name,
                    v4: matches!(kind, A | ANY),
                    v6: matches!(kind, AAAA | ANY),
                    only_me: class & TOP != 0,
                });
            }
        }
        return Some(Read::Questions { id, asked });
    }
    for _ in 0..questions.min(64) {
        read_name(bytes, &mut at)?;
        at += 4;
    }
    let mut answers = Vec::new();
    let records = usize::from(number(6)) + usize::from(number(8)) + usize::from(number(10));
    for _ in 0..records.min(128) {
        // What comes after something broken cannot be found.
        let Some(name) = read_name(bytes, &mut at) else {
            break;
        };
        let Some(kind) = read_u16(bytes, &mut at) else {
            break;
        };
        let Some(class) = read_u16(bytes, &mut at) else {
            break;
        };
        at += 4;
        let Some(length) = read_u16(bytes, &mut at) else {
            break;
        };
        let Some(value) = bytes.get(at..at + usize::from(length)) else {
            break;
        };
        at += value.len();
        let ip = match kind {
            A => <[u8; 4]>::try_from(value)
                .ok()
                .map(|ip| IpAddr::V4(Ipv4Addr::from(ip))),
            AAAA => <[u8; 16]>::try_from(value)
                .ok()
                .map(|ip| IpAddr::V6(Ipv6Addr::from(ip))),
            _ => None,
        };
        if let Some(ip) = ip.filter(|_| class & !TOP == IN && is_name(&name)) {
            answers.push((name, ip));
        }
    }
    Some(Read::Answers(answers))
}

impl Question {
    /// Our answer, or nothing if the name has no address of this kind. `old` is for programs that
    /// know nothing of multicast and ask like any DNS server.
    pub fn answer(&self, ips: &[IpAddr], old: Option<u16>) -> Option<Vec<u8>> {
        let fits = |ip: &&IpAddr| if ip.is_ipv4() { self.v4 } else { self.v6 };
        let ips: Vec<_> = ips.iter().filter(fits).take(4).collect();
        if ips.is_empty() {
            return None;
        }
        let mut bytes = Vec::new();
        bytes.extend(old.unwrap_or(0).to_be_bytes());
        bytes.extend([
            0x84,
            0,
            0,
            u8::from(old.is_some()),
            0,
            ips.len() as u8,
            0,
            0,
            0,
            0,
        ]);
        if old.is_some() {
            write_name(&mut bytes, &self.name);
            let kind = if self.v4 && self.v6 {
                ANY
            } else if self.v4 {
                A
            } else {
                AAAA
            };
            bytes.extend(kind.to_be_bytes());
            bytes.extend(IN.to_be_bytes());
        }
        for ip in ips {
            write_name(&mut bytes, &self.name);
            let kind = if ip.is_ipv4() { A } else { AAAA };
            bytes.extend(kind.to_be_bytes());
            bytes.extend((if old.is_some() { IN } else { IN | TOP }).to_be_bytes());
            bytes.extend((if old.is_some() { 10 } else { LIFE }).to_be_bytes());
            match ip {
                IpAddr::V4(ip) => {
                    bytes.extend([0, 4]);
                    bytes.extend(ip.octets());
                }
                IpAddr::V6(ip) => {
                    bytes.extend([0, 16]);
                    bytes.extend(ip.octets());
                }
            }
        }
        Some(bytes)
    }
}

fn read_u16(bytes: &[u8], at: &mut usize) -> Option<u16> {
    let value = bytes.get(*at..)?.first_chunk::<2>()?;
    *at += 2;
    Some(u16::from_be_bytes(*value))
}

/// In small letters. Names can go on at an earlier place in the message.
fn read_name(bytes: &[u8], at: &mut usize) -> Option<String> {
    let mut name = String::new();
    let mut place = *at;
    let mut jumped = false;
    // Each step adds a label or goes back, so there cannot be many.
    for _ in 0..64 {
        let length = *bytes.get(place)?;
        match length {
            0 => {
                if !jumped {
                    *at = place + 1;
                }
                return Some(name);
            }
            1..=63 => {
                let label = bytes.get(place + 1..place + 1 + usize::from(length))?;
                if !name.is_empty() {
                    name.push('.');
                }
                let letters = label
                    .iter()
                    .map(|byte| char::from(byte.to_ascii_lowercase()));
                name.extend(letters);
                if name.len() > 512 {
                    return None;
                }
                place += 1 + usize::from(length);
            }
            0xc0.. => {
                let low = *bytes.get(place + 1)?;
                if !jumped {
                    *at = place + 2;
                    jumped = true;
                }
                let before = usize::from(length & 0x3f) << 8 | usize::from(low);
                if before >= place {
                    return None;
                }
                place = before;
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_random_names_count() {
        assert!(is_name(&new_name()));
        assert!(is_name("1f4712db-ea17-4bcf-a596-105139dfd8bf.local"));
        for name in [
            "printer.local",
            "",
            ".local",
            "1f4712db-ea17-4bcf-a596-105139dfd8bf.com",
        ] {
            assert!(!is_name(name));
        }
    }

    #[test]
    fn questions_and_answers_fit_together() {
        let name = new_name();
        let ips = ["192.168.1.7".parse().unwrap(), "fd00::1".parse().unwrap()];
        let Some(Read::Questions { asked, .. }) = read(&question(&name)) else {
            panic!()
        };
        assert_eq!(asked.len(), 2);
        let answers: Vec<_> = asked
            .iter()
            .flat_map(|asked| match read(&asked.answer(&ips, None).unwrap()) {
                Some(Read::Answers(answers)) => answers,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(answers, [(name.clone(), ips[0]), (name.clone(), ips[1])]);
        assert!(asked[1].answer(&ips[..1], None).is_none());
        // Asked for by an old program, it repeats the question and the number.
        let old = asked[0].answer(&ips, Some(7)).unwrap();
        assert_eq!(old[..2], [0, 7]);
        assert_eq!(read(&old), Some(Read::Answers(vec![(name, ips[0])])));
    }

    #[test]
    fn broken_messages_end() {
        let whole = question(&new_name());
        for end in 0..whole.len() {
            assert!(read(&whole[..end]).is_none());
        }
        // A name that goes on where it began.
        let mut round = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        round.extend([0xc0, 12, 0, 1, 0, 1]);
        assert!(read(&round).is_none());
    }
}
