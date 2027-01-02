//! STUN and TURN messages (RFC 8489 and 8656), as far as servers and the relay need them. ICE
//! between the two sides is done by `str0m`.
//!
//! The relay in the browser process decides by [`Message::parse`] what may leave, so it is strict:
//! nothing passes that is not a STUN message from the first to the last byte.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::crypto::{hmac_sha1, random};

pub const COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
pub const HEADER: usize = 20;
/// More would be split by the network.
pub const LONGEST: usize = 1500;

pub type Id = [u8; 12];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Request,
    Indication,
    Success,
    Error,
}

pub const BINDING: u16 = 1;
pub const ALLOCATE: u16 = 3;
pub const REFRESH: u16 = 4;
pub const SEND: u16 = 6;
pub const DATA: u16 = 7;
pub const CREATE_PERMISSION: u16 = 8;
pub const CHANNEL_BIND: u16 = 9;

pub const MAPPED_ADDRESS: u16 = 0x01;
pub const USERNAME: u16 = 0x06;
pub const MESSAGE_INTEGRITY: u16 = 0x08;
pub const ERROR_CODE: u16 = 0x09;
pub const CHANNEL_NUMBER: u16 = 0x0c;
pub const LIFETIME: u16 = 0x0d;
pub const XOR_PEER_ADDRESS: u16 = 0x12;
pub const DATA_ATTRIBUTE: u16 = 0x13;
pub const REALM: u16 = 0x14;
pub const NONCE: u16 = 0x15;
pub const XOR_RELAYED_ADDRESS: u16 = 0x16;
pub const REQUESTED_TRANSPORT: u16 = 0x19;
pub const XOR_MAPPED_ADDRESS: u16 = 0x20;

#[derive(Clone, Copy, Debug)]
pub struct Message<'a> {
    pub class: Class,
    pub method: u16,
    pub id: Id,
    whole: &'a [u8],
}

impl<'a> Message<'a> {
    /// `None` unless all of `bytes` is one well-formed message.
    pub fn parse(bytes: &'a [u8]) -> Option<Message<'a>> {
        let header = bytes.first_chunk::<HEADER>()?;
        let kind = u16::from_be_bytes([header[0], header[1]]);
        let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
        if kind & 0xc000 != 0 || header[4..8] != COOKIE || !length.is_multiple_of(4) {
            return None;
        }
        if bytes.len() != HEADER + length || bytes.len() > LONGEST {
            return None;
        }
        let class = match (kind >> 7 & 2) | (kind >> 4 & 1) {
            0 => Class::Request,
            1 => Class::Indication,
            2 => Class::Success,
            _ => Class::Error,
        };
        let method = kind & 0xf | kind >> 1 & 0x70 | kind >> 2 & 0xf80;
        let id = header[8..].try_into().ok()?;
        let message = Message {
            class,
            method,
            id,
            whole: bytes,
        };
        let mut rest = &bytes[HEADER..];
        while !rest.is_empty() {
            let (_, _, after) = split(rest)?;
            rest = after;
        }
        Some(message)
    }

    pub fn attributes(&self) -> impl Iterator<Item = (u16, &'a [u8])> + use<'a> {
        let mut rest = &self.whole[HEADER..];
        std::iter::from_fn(move || {
            let (kind, value, after) = split(rest)?;
            rest = after;
            Some((kind, value))
        })
    }

    pub fn attribute(&self, wanted: u16) -> Option<&'a [u8]> {
        self.attributes()
            .find(|(kind, _)| *kind == wanted)
            .map(|(_, value)| value)
    }

    pub fn address(&self, wanted: u16) -> Option<SocketAddr> {
        let is_mixed = wanted != MAPPED_ADDRESS;
        read_address(self.attribute(wanted)?, is_mixed.then_some(&self.id))
    }

    /// What the server sees as our address.
    pub fn mapped_address(&self) -> Option<SocketAddr> {
        self.address(XOR_MAPPED_ADDRESS)
            .or_else(|| self.address(MAPPED_ADDRESS))
    }

    pub fn number(&self, wanted: u16) -> Option<u32> {
        Some(u32::from_be_bytes(self.attribute(wanted)?.try_into().ok()?))
    }

    pub fn text(&self, wanted: u16) -> Option<&'a str> {
        str::from_utf8(self.attribute(wanted)?).ok()
    }

    pub fn error(&self) -> Option<(u16, String)> {
        let value = self.attribute(ERROR_CODE)?;
        let ([_, _, hundreds, rest], reason) = value.split_first_chunk::<4>()?;
        let code = u16::from(hundreds & 7) * 100 + u16::from(*rest);
        Some((code, String::from_utf8_lossy(reason).into_owned()))
    }

    /// Whether whoever wrote it knows `key`.
    pub fn is_signed_with(&self, key: &[u8]) -> bool {
        let mut at = HEADER;
        while let Some((kind, value, after)) = split(&self.whole[at..]) {
            if kind == MESSAGE_INTEGRITY {
                // It is made with a length that ends with it.
                let length = ((at + 24 - HEADER) as u16).to_be_bytes();
                let made = hmac_sha1(key, &[&self.whole[..2], &length, &self.whole[4..at]]);
                return crate::crypto::same_in_constant_time(value, &made);
            }
            at = self.whole.len() - after.len();
        }
        false
    }
}

fn split(rest: &[u8]) -> Option<(u16, &[u8], &[u8])> {
    let ([a, b, c, d], after) = rest.split_first_chunk::<4>()?;
    let length = usize::from(u16::from_be_bytes([*c, *d]));
    let value = after.get(..length)?;
    Some((
        u16::from_be_bytes([*a, *b]),
        value,
        after.get(length.next_multiple_of(4)..)?,
    ))
}

fn read_address(value: &[u8], id: Option<&Id>) -> Option<SocketAddr> {
    let ([_, family, p1, p2], ip) = value.split_first_chunk::<4>()?;
    let mut port = u16::from_be_bytes([*p1, *p2]);
    let mut mask = [0; 16];
    if let Some(id) = id {
        mask[..4].copy_from_slice(&COOKIE);
        mask[4..].copy_from_slice(id);
        port ^= 0x2112;
    }
    let ip = match family {
        1 => {
            let mut bytes: [u8; 4] = ip.try_into().ok()?;
            bytes
                .iter_mut()
                .zip(mask)
                .for_each(|(byte, mask)| *byte ^= mask);
            IpAddr::V4(Ipv4Addr::from(bytes))
        }
        2 => {
            let mut bytes: [u8; 16] = ip.try_into().ok()?;
            bytes
                .iter_mut()
                .zip(mask)
                .for_each(|(byte, mask)| *byte ^= mask);
            IpAddr::V6(Ipv6Addr::from(bytes))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

/// Writes messages.
pub struct Writer {
    pub id: Id,
    bytes: Vec<u8>,
}

impl Writer {
    pub fn new(class: Class, method: u16) -> Writer {
        Writer::with_id(class, method, random())
    }

    pub fn with_id(class: Class, method: u16, id: Id) -> Writer {
        let class = match class {
            Class::Request => 0,
            Class::Indication => 0x010,
            Class::Success => 0x100,
            Class::Error => 0x110,
        };
        let kind = method & 0xf | (method & 0x70) << 1 | (method & 0xf80) << 2 | class;
        let mut bytes = Vec::with_capacity(128);
        bytes.extend(kind.to_be_bytes());
        bytes.extend([0, 0]);
        bytes.extend(COOKIE);
        bytes.extend(id);
        Writer { id, bytes }
    }

    pub fn attribute(mut self, kind: u16, value: &[u8]) -> Writer {
        self.bytes.extend(kind.to_be_bytes());
        self.bytes.extend((value.len() as u16).to_be_bytes());
        self.bytes.extend(value);
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        let length = ((self.bytes.len() - HEADER) as u16).to_be_bytes();
        self.bytes[2..4].copy_from_slice(&length);
        self
    }

    pub fn address(self, kind: u16, address: SocketAddr) -> Writer {
        let mut mask = [0; 16];
        mask[..4].copy_from_slice(&COOKIE);
        mask[4..].copy_from_slice(&self.id);
        let port = (address.port() ^ 0x2112).to_be_bytes();
        let mut value = vec![0, 1, port[0], port[1]];
        match address.ip().to_canonical() {
            IpAddr::V4(ip) => value.extend(ip.octets().iter().zip(mask).map(|(a, b)| a ^ b)),
            IpAddr::V6(ip) => {
                value[1] = 2;
                value.extend(ip.octets().iter().zip(mask).map(|(a, b)| a ^ b));
            }
        }
        self.attribute(kind, &value)
    }

    pub fn signed(mut self, key: &[u8]) -> Writer {
        let length = ((self.bytes.len() + 24 - HEADER) as u16).to_be_bytes();
        self.bytes[2..4].copy_from_slice(&length);
        let made = hmac_sha1(key, &[&self.bytes]);
        self.attribute(MESSAGE_INTEGRITY, &made)
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 5769, section 2.1 and 2.2.
    const REQUEST: &[u8] = b"\x00\x01\x00\x58\x21\x12\xa4\x42\xb7\xe7\xa7\x01\xbc\x34\xd6\x86\xfa\x87\xdf\xae\
        \x80\x22\x00\x10STUN test client\x00\x24\x00\x04\x6e\x00\x01\xff\
        \x80\x29\x00\x08\x93\x2f\xf9\xb1\x51\x26\x3b\x36\x00\x06\x00\x09evtj:h6vY\x20\x20\x20\
        \x00\x08\x00\x14\x9a\xea\xa7\x0c\xbf\xd8\xcb\x56\x78\x1e\xf2\xb5\xb2\xd3\xf2\x49\xc1\xb5\x71\xa2\
        \x80\x28\x00\x04\xe5\x7a\x3b\xcf";
    const RESPONSE: &[u8] = b"\x01\x01\x00\x3c\x21\x12\xa4\x42\xb7\xe7\xa7\x01\xbc\x34\xd6\x86\xfa\x87\xdf\xae\
        \x80\x22\x00\x0btest vector\x20\x00\x20\x00\x08\x00\x01\xa1\x47\xe1\x12\xa6\x43\
        \x00\x08\x00\x14\x2b\x91\xf5\x99\xfd\x9e\x90\xc3\x8c\x74\x89\xf9\x2a\xf9\xba\x53\xf0\x6b\xe7\xd7\
        \x80\x28\x00\x04\xc0\x7d\x4c\x96";

    #[test]
    fn known_messages_are_read() {
        let request = Message::parse(REQUEST).unwrap();
        assert_eq!((request.class, request.method), (Class::Request, BINDING));
        assert_eq!(request.text(USERNAME), Some("evtj:h6vY"));
        assert!(request.is_signed_with(b"VOkJxbRl1RmTxUk/WvJxBt"));
        assert!(!request.is_signed_with(b"VOkJxbRl1RmTxUk/WvJxBu"));
        let response = Message::parse(RESPONSE).unwrap();
        assert_eq!(response.class, Class::Success);
        assert_eq!(
            response.mapped_address(),
            Some("192.0.2.1:32853".parse().unwrap())
        );
    }

    #[test]
    fn known_messages_are_written() {
        let id = Message::parse(REQUEST).unwrap().id;
        let written = Writer::with_id(Class::Request, BINDING, id)
            .attribute(0x8022, b"STUN test client")
            .attribute(0x24, &[0x6e, 0, 1, 0xff])
            .attribute(0x8029, &REQUEST[52..60]);
        // The example fills up with spaces, we with zeros, so only the parts can be compared.
        assert_eq!(written.bytes[HEADER..], REQUEST[HEADER..60]);
        let written = written.attribute(USERNAME, b"evtj").signed(b"key").finish();
        let read = Message::parse(&written).unwrap();
        assert!(read.is_signed_with(b"key"));
        for method in [ALLOCATE, CHANNEL_BIND, 0xabc] {
            for class in [
                Class::Request,
                Class::Indication,
                Class::Success,
                Class::Error,
            ] {
                let bytes = Writer::new(class, method).finish();
                let read = Message::parse(&bytes).unwrap();
                assert_eq!((read.class, read.method), (class, method));
            }
        }
        for address in ["[2001:db8::1]:99", "1.2.3.4:5"] {
            let address = address.parse().unwrap();
            let bytes = Writer::new(Class::Request, 1)
                .address(XOR_PEER_ADDRESS, address)
                .finish();
            assert_eq!(
                Message::parse(&bytes).unwrap().address(XOR_PEER_ADDRESS),
                Some(address)
            );
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for end in 0..REQUEST.len() {
            assert!(Message::parse(&REQUEST[..end]).is_none());
        }
        let mut longer = REQUEST.to_vec();
        longer.push(0);
        assert!(Message::parse(&longer).is_none());
        // An attribute that would go beyond the end.
        let mut broken = REQUEST.to_vec();
        broken[23] = 0xff;
        assert!(Message::parse(&broken).is_none());
    }
}
