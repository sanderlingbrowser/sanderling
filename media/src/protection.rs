//! Films that only play with a key from the site. There is no way to get one here, so all that this
//! does is to recognize them.

use crate::demux::{mp4, webm};

/// Why a file with such a film does not play. Players say this and nothing else about it.
pub const PROTECTED: &str = "the film is protected";

/// What a page needs to ask for the key, as `encrypted` events have it.
#[derive(Debug, PartialEq)]
pub struct Protection {
    /// `cenc` or `webm`.
    pub kind: &'static str,
    pub data: Vec<u8>,
}

/// Whether this is the start of a stream with pictures or sound that need a key. Everything else,
/// also what is damaged or has not arrived completely, is none.
pub fn protection(data: &[u8]) -> Option<Protection> {
    mp4::protection(data)
        .map(|data| Protection { kind: "cenc", data })
        .or_else(|| webm::protection(data).map(|data| Protection { kind: "webm", data }))
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::demux::StreamParser;
    use crate::format::Invalid;

    fn film(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/tests/files/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn boxed(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let size = content.len() as u32 + 8;
        [&size.to_be_bytes()[..], kind, content].concat()
    }

    /// Names the kind of its pictures as a protected film does, and adds this to its `moov`.
    fn protected(mut film: Vec<u8>, extra: &[u8]) -> Vec<u8> {
        let place = |film: &[u8], kind: &[u8]| {
            film.windows(4).position(|name| name == kind).expect("no such box")
        };
        let entry = place(&film, b"avc1");
        // The brands at the start of the file have the same name.
        let start = place(&film, b"stsd");
        let entry = if entry < start { start + place(&film[start..], b"avc1") } else { entry };
        film[entry..entry + 4].copy_from_slice(b"encv");
        let moov = place(&film, b"moov") - 4;
        let size = u32::from_be_bytes(film[moov..moov + 4].try_into().unwrap());
        let end = moov + size as usize;
        film[moov..moov + 4].copy_from_slice(&(size + extra.len() as u32).to_be_bytes());
        film.splice(end..end, extra.iter().copied());
        film
    }

    #[test]
    fn recognizes_protected_mp4() {
        let keys = [boxed(b"pssh", b"one"), boxed(b"pssh", b"another")].concat();
        let extra = [boxed(b"free", b"x"), keys.clone()].concat();
        let film = protected(film("video.frag.mp4"), &extra);
        assert_eq!(protection(&film), Some(Protection { kind: "cenc", data: keys }));
        assert_eq!(protection(&film[..200]), None);

        let mut stream = StreamParser::Mp4(Default::default());
        let result = stream.push(Bytes::from(film), &mut Vec::new());
        assert_eq!(result, Err(Invalid(PROTECTED)));
    }

    #[test]
    fn recognizes_protected_webm() {
        let element = |id: &[u8], content: &[u8]| {
            [id, &[0x80 | u8::try_from(content.len()).unwrap()], content].concat()
        };
        let key = element(&[0x47, 0xe2], b"the key");
        let encryption = element(&[0x50, 0x35], &key);
        let encodings = element(&[0x6d, 0x80], &element(&[0x62, 0x40], &encryption));
        let codec = element(&[0x86], b"V_VP9");
        let entry = element(&[0xae], &[codec, encodings].concat());
        let tracks = element(&[0x16, 0x54, 0xae, 0x6b], &entry);
        let mut film = element(&[0x1a, 0x45, 0xdf, 0xa3], b"");
        // The size of a segment that is still being made is not known.
        film.extend([0x18, 0x53, 0x80, 0x67, 0xff]);
        film.extend(&tracks);
        assert_eq!(protection(&film), Some(Protection { kind: "webm", data: b"the key".to_vec() }));

        let mut stream = StreamParser::WebM(Default::default());
        let result = stream.push(Bytes::from(film), &mut Vec::new());
        assert_eq!(result, Err(Invalid(PROTECTED)));
    }

    #[test]
    fn others_are_not() {
        for name in ["video.frag.mp4", "index-first.mp4", "both.webm", "alpha.webm", "tone.mp3"] {
            assert_eq!(protection(&film(name)), None, "{name}");
        }
        assert_eq!(protection(b""), None);
        assert_eq!(protection(&[0xff; 64]), None);
    }
}
