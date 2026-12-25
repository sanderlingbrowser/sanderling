//! Takes files and streams apart into samples.

pub mod mp4;
pub mod webm;

use bytes::{Bytes, BytesMut};

use crate::format::{Micros, Parsed, Sample, Track};

/// What a part of a stream turned out to be.
#[derive(Debug)]
pub enum Piece {
    /// The start of a stream. More samples than before may follow it, in other codecs.
    Start {
        tracks: Vec<Track>,
        duration: Option<Micros>,
    },
    /// A sample of the track with this id.
    Sample(u32, Sample),
}

/// Takes a stream apart as it arrives, for Media Source Extensions and for files in which the
/// samples can only be found by reading from the start.
pub enum StreamParser {
    Mp4(mp4::Stream),
    WebM(webm::Stream),
}

impl StreamParser {
    pub fn push(&mut self, data: Bytes, pieces: &mut Vec<Piece>) -> Parsed<()> {
        match self {
            StreamParser::Mp4(stream) => stream.push(data, pieces),
            StreamParser::WebM(stream) => stream.push(data, pieces),
        }
    }

    /// Forgets a segment that arrived in part, but not the start of the stream.
    pub fn reset(&mut self) {
        match self {
            StreamParser::Mp4(stream) => stream.reset(),
            StreamParser::WebM(stream) => stream.reset(),
        }
    }

    /// Whether it is in the middle of a segment.
    pub fn in_segment(&self) -> bool {
        match self {
            StreamParser::Mp4(stream) => stream.in_segment(),
            StreamParser::WebM(stream) => stream.in_segment(),
        }
    }
}

/// Bytes that have arrived but not been used. Does not copy if each piece is used whole.
#[derive(Default)]
pub(crate) struct Pending(Bytes);

impl Pending {
    pub fn push(&mut self, data: Bytes) {
        if self.0.is_empty() {
            self.0 = data;
        } else {
            // Only copies what is there if it is shared or has no room left.
            let mut joined = match std::mem::take(&mut self.0).try_into_mut() {
                Ok(joined) => joined,
                Err(shared) => {
                    let mut joined = BytesMut::with_capacity((shared.len() + data.len()) * 2);
                    joined.extend_from_slice(&shared);
                    joined
                },
            };
            joined.extend_from_slice(&data);
            self.0 = joined.freeze();
        }
    }

    pub fn bytes(&self) -> &Bytes {
        &self.0
    }

    pub fn take(&mut self, count: usize) -> Bytes {
        self.0.split_to(count)
    }

    pub fn clear(&mut self) {
        self.0 = Bytes::new();
    }
}
