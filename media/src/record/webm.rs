//! Writes WebM that can be read while it is made, as browsers write it: it does not say how long it
//! is, and neither do its clusters.

use bytes::{BufMut, Bytes, BytesMut};

use crate::format::Micros;

const VIDEO: u8 = 1;
const AUDIO: u8 = 2;
/// The time of a block is counted from its cluster, in 16 bits.
const LONGEST_CLUSTER: i64 = 30_000;

/// An element that can hold others.
fn element(id: u32, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 12);
    put_id(id, &mut out);
    out.put_u64(1 << 56 | content.len() as u64);
    out.extend_from_slice(content);
    out
}

fn put_id(id: u32, out: &mut Vec<u8>) {
    let bytes = id.to_be_bytes();
    out.extend_from_slice(&bytes[id.leading_zeros() as usize / 8..]);
}

fn number(id: u32, value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    element(id, &bytes[(value.leading_zeros() as usize / 8).min(7)..])
}

fn text(id: u32, value: &str) -> Vec<u8> {
    element(id, value.as_bytes())
}

/// What the file contains.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Contents {
    /// The size of the pictures, if there are any.
    pub video: Option<(u32, u32)>,
    /// How many channels the sound has, if there is any.
    pub audio: Option<u8>,
}

/// One frame of VP8 or one packet of Opus.
#[derive(Debug)]
pub struct Piece {
    pub is_video: bool,
    pub time: Micros,
    pub key: bool,
    pub data: Bytes,
}

pub struct Writer {
    /// The time of the cluster, in milliseconds.
    cluster: Option<i64>,
    last: i64,
    has_video: bool,
}

impl Writer {
    pub fn new(contents: Contents, out: &mut Vec<u8>) -> Self {
        let kind = [
            number(0x4286, 1),
            number(0x42f7, 1),
            number(0x42f2, 4),
            number(0x42f3, 8),
            text(0x4282, "webm"),
            number(0x4287, 4),
            number(0x4285, 2),
        ];
        out.extend(element(0x1a45_dfa3, &kind.concat()));
        begin(0x1853_8067, out);
        let info = [
            number(0x002a_d7b1, 1_000_000),
            text(0x4d80, "Sanderling"),
            text(0x5741, "Sanderling"),
        ];
        out.extend(element(0x1549_a966, &info.concat()));
        let mut tracks = Vec::new();
        if let Some((width, height)) = contents.video {
            let size = [number(0xb0, width.into()), number(0xba, height.into())];
            let track = [
                number(0xd7, VIDEO.into()),
                number(0x73c5, VIDEO.into()),
                number(0x83, 1),
                text(0x86, "V_VP8"),
                element(0xe0, &size.concat()),
            ];
            tracks.extend(element(0xae, &track.concat()));
        }
        if let Some(channels) = contents.audio {
            let mut head = b"OpusHead\x01".to_vec();
            head.put_u8(channels);
            // What the encoder adds before: 6.5 ms.
            head.put_u16_le(312);
            head.put_u32_le(48_000);
            head.put_slice(&[0; 3]);
            let kind =
                [element(0xb5, &48_000f64.to_be_bytes()), number(0x9f, channels.into())];
            let track = [
                number(0xd7, AUDIO.into()),
                number(0x73c5, AUDIO.into()),
                number(0x83, 2),
                text(0x86, "A_OPUS"),
                element(0x63a2, &head),
                number(0x56aa, 6_500_000),
                number(0x56bb, 80_000_000),
                element(0xe1, &kind.concat()),
            ];
            tracks.extend(element(0xae, &track.concat()));
        }
        out.extend(element(0x1654_ae6b, &tracks));
        Self { cluster: None, last: 0, has_video: contents.video.is_some() }
    }

    /// Pieces have to come in the order of their time.
    pub fn write(&mut self, piece: &Piece, out: &mut Vec<u8>) {
        let time = (piece.time / 1000).max(self.last);
        self.last = time;
        let starts = piece.key && piece.is_video;
        let cluster = match self.cluster {
            Some(start) if !starts && time - start < LONGEST_CLUSTER => start,
            // Without pictures, everything is a key, and one cluster for each would be wasteful.
            Some(start) if !self.has_video && time - start < 5000 => start,
            _ => {
                begin(0x1f43_b675, out);
                out.extend(number(0xe7, time as u64));
                self.cluster = Some(time);
                time
            },
        };
        let mut head = BytesMut::with_capacity(16);
        head.put_u8(0xa3);
        head.put_u32(1 << 28 | (piece.data.len() as u32 + 4));
        head.put_u8(0x80 | if piece.is_video { VIDEO } else { AUDIO });
        head.put_i16((time - cluster) as i16);
        head.put_u8(if piece.key { 0x80 } else { 0 });
        out.extend_from_slice(&head);
        out.extend_from_slice(&piece.data);
    }
}

/// An element whose size is not known.
fn begin(id: u32, out: &mut Vec<u8>) {
    put_id(id, out);
    out.put_u64(0x01ff_ffff_ffff_ffff);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::Piece as Read;
    use crate::demux::webm::Stream;
    use crate::format::Codec;

    /// By our own reader, however the file is cut.
    #[test]
    fn can_be_read() {
        let mut file = Vec::new();
        let contents = Contents { video: Some((640, 361)), audio: Some(2) };
        let mut writer = Writer::new(contents, &mut file);
        let mut written = Vec::new();
        for number in 0..4000i64 {
            let is_video = number % 3 == 0;
            let piece = Piece {
                is_video,
                time: number * 20_000,
                key: !is_video || number % 900 == 0,
                data: Bytes::from(vec![number as u8; 1 + number as usize % 700]),
            };
            writer.write(&piece, &mut file);
            written.push((is_video, piece.time, piece.key, piece.data));
        }
        let mut stream = Stream::default();
        let mut pieces = Vec::new();
        for part in file.chunks(977) {
            stream.push(Bytes::copy_from_slice(part), &mut pieces).unwrap();
        }
        stream.finish(&mut pieces);
        let mut read = Vec::new();
        let mut tracks = Vec::new();
        for piece in pieces {
            match piece {
                Read::Start { tracks: new, duration } => {
                    assert_eq!(duration, None);
                    tracks = new;
                },
                Read::Sample(track, sample) => {
                    read.push((track == 1, sample.pts, sample.key, sample.data));
                },
            }
        }
        assert_eq!(tracks.len(), 2);
        assert_eq!((tracks[0].codec, tracks[0].width, tracks[0].height), (Codec::Vp8, 640, 361));
        assert_eq!((tracks[1].codec, tracks[1].channels), (Codec::Opus, 2));
        read.sort_by_key(|(_, time, ..)| *time);
        assert!(read == written, "{} read, {} written", read.len(), written.len());
    }
}
