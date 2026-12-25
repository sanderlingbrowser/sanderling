//! Tests with files that are made to use up memory or time.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use bytes::Bytes;

use crate::demux::{Piece, StreamParser, mp4};
use crate::file::{File, Report};
use crate::source::MediaSource;
use crate::stretch::{Frame, Stretch};
use crate::web_audio::decode_file;

fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let content = parts.concat();
    let mut out = (content.len() as u32 + 8).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(content);
    out
}

fn numbers(numbers: &[u32]) -> Vec<u8> {
    numbers.iter().flat_map(|number| number.to_be_bytes()).collect()
}

/// A track with VP9, with these tables.
fn trak(id: u32, tables: &[&[u8]]) -> Vec<u8> {
    let mut entry = vec![0; 78];
    (entry[25], entry[27]) = (16, 16);
    let stsd = boxed(b"stsd", &[&numbers(&[0, 1]), &boxed(b"vp09", &[&entry])]);
    let stbl = boxed(b"stbl", &[&stsd, &tables.concat()]);
    let mdhd = boxed(b"mdhd", &[&numbers(&[0, 0, 0, 1_000_000, 0])]);
    let mdia = boxed(b"mdia", &[&mdhd, &boxed(b"minf", &[&stbl])]);
    boxed(b"trak", &[&boxed(b"tkhd", &[&numbers(&[0, 0, 0, id])]), &mdia])
}

fn moov(parts: &[&[u8]]) -> Vec<u8> {
    let mvhd = boxed(b"mvhd", &[&numbers(&[0, 0, 0, 1000, 1000])]);
    boxed(b"moov", &[&mvhd, &parts.concat()])
}

/// So many samples of the same size, all in one chunk.
fn alike(count: u32, size: u32, chunks: u32) -> Vec<u8> {
    let mut offsets = vec![0, chunks];
    offsets.resize(2 + chunks as usize, 100);
    [
        boxed(b"stsz", &[&numbers(&[0, size, count])]),
        boxed(b"stco", &[&numbers(&offsets)]),
        boxed(b"stsc", &[&numbers(&[0, 1, 1, count.div_ceil(chunks), 1])]),
        boxed(b"stts", &[&numbers(&[0, 1, count, 1])]),
    ]
    .concat()
}

fn wav(rate: u32, seconds: usize) -> Bytes {
    let count = seconds * 1000;
    let mut data = b"RIFF".to_vec();
    data.extend((36 + count as u32).to_le_bytes());
    data.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    data.extend(rate.to_le_bytes());
    data.extend(rate.to_le_bytes());
    data.extend(b"\x01\0\x08\0data");
    data.extend((count as u32).to_le_bytes());
    data.resize(data.len() + count, 128);
    data.into()
}

#[test]
fn odd_sample_rates() {
    for rate in [1, 100, 5_000_000, u32::MAX] {
        assert!(decode_file(wav(rate, 10), 48_000).is_err(), "{rate}");
    }
    assert!(decode_file(wav(8000, 10), 48_000).is_ok());
}

/// FLAC says in a few bytes that tens of thousands of samples are all the same.
fn flac(frames: u32) -> Vec<u8> {
    fn sum(data: &[u8], bits: u32, polynomial: u32) -> u32 {
        data.iter().fold(0, |sum, byte| {
            (0..8).fold(sum ^ u32::from(*byte) << (bits - 8), |sum, _| {
                let next = sum << 1;
                (if sum >> (bits - 1) & 1 == 1 { next ^ polynomial } else { next })
                    & ((1 << bits) - 1)
            })
        })
    }
    let mut data = b"fLaC\x80\0\0\x22".to_vec();
    data.extend([0x80, 0, 0x80, 0, 0, 0, 0, 0, 0, 0]);
    // 48 kHz, eight channels, 16 bits, of unknown length.
    data.extend((48_000u64 << 44 | 7 << 41 | 15 << 36).to_be_bytes());
    data.extend([0; 16]);
    for number in 0..frames {
        // 32768 samples in each.
        let mut frame = vec![0xff, 0xf8, 0xfa, 0x78];
        frame.extend(char::from_u32(number).unwrap().to_string().bytes());
        frame.push(sum(&frame, 8, 7) as u8);
        for _ in 0..8 {
            frame.extend([0, 0, 1]);
        }
        frame.extend((sum(&frame, 16, 0x8005) as u16).to_be_bytes());
        data.extend(frame);
    }
    data
}

#[test]
fn sound_that_grows() {
    let short = decode_file(flac(10).into(), 48_000);
    assert_eq!(short.err(), None);
    let long = flac(100);
    assert!(long.len() < 4_000);
    let error = decode_file(long.into(), 48_000).err();
    assert_eq!(error.as_deref(), Some("the sound is too long"));
}

#[test]
fn many_tracks_without_data() {
    let tables = alike(1 << 24, 1, 1);
    let tracks: Vec<u8> = (1..=6).flat_map(|id| trak(id, &[&tables])).collect();
    let movie = mp4::movie(&moov(&[&tracks])[8..]).unwrap();
    let entries: usize = movie.tracks.iter().map(|track| track.index.len()).sum();
    assert!(entries <= 1 << 22, "{entries}");
}

fn fragmented() -> Vec<u8> {
    let mvex = boxed(b"mvex", &[&boxed(b"trex", &[&numbers(&[0, 1, 1, 100, 0, 0])])]);
    moov(&[&trak(1, &[]), &mvex])
}

fn traf(samples: u32) -> Vec<u8> {
    boxed(b"traf", &[
        &boxed(b"tfhd", &[&numbers(&[0, 1])]),
        &boxed(b"trun", &[&numbers(&[0, samples])]),
    ])
}

#[test]
fn many_fragments_without_data() {
    // Many tracks in one fragment.
    let mut stream = mp4::Stream::default();
    let mut pieces = Vec::new();
    stream.push(fragmented().into(), &mut pieces).unwrap();
    let trafs = traf(1 << 16).repeat(1000);
    assert!(stream.push(boxed(b"moof", &[&trafs]).into(), &mut pieces).is_err());

    // Many fragments.
    let mut stream = mp4::Stream::default();
    let mut pieces = Vec::new();
    let mut data = fragmented();
    let fragment = [boxed(b"moof", &[&traf(1 << 16)]), boxed(b"mdat", &[&[0]])].concat();
    data.extend(fragment.repeat(500));
    let _ = stream.push(data.into(), &mut pieces);
    let samples = pieces.iter().filter(|piece| matches!(piece, Piece::Sample(..))).count();
    assert!(samples < 1 << 17, "{samples}");
}

/// A small file whose index has the same large sample many times, each a microsecond long.
#[test]
fn same_bytes_many_times() {
    const SIZE: usize = 16 << 20;
    let index = alike(300, SIZE as u32, 300);
    let mut data = moov(&[&trak(1, &[&index])]);
    let at = data.len();
    data.resize(at + SIZE + 200, 0);
    let file = File::new();
    file.set_size(data.len() as u64);
    // In two parts, so that each sample has to be put together.
    let second = data.split_off(at + SIZE / 2);
    file.push(data.into());
    file.push(second.into());
    file.end();
    file.play();
    let (sender, receiver) = channel();
    let feeder = file.clone();
    let thread = std::thread::spawn(move || {
        feeder.feed(Arc::new(move |report| {
            if let Report::Failed(reason) = report {
                let _ = sender.send(reason);
            }
            !matches!(report, Report::Fetch(_))
        }))
    });
    let failed = receiver.recv_timeout(Duration::from_secs(20));
    let bytes = file.source.bytes();
    file.close();
    thread.join().unwrap();
    assert!(bytes <= 540 << 20, "{bytes}");
    assert!(failed.is_ok());
}

/// A server that never stops sending.
#[test]
fn endless_file() {
    let file = File::new();
    let part = Bytes::from(vec![0; 16 << 20]);
    for _ in 0..200 {
        file.push(part.clone());
    }
    assert!(file.held() <= 2 << 30, "{}", file.held());
}

#[test]
fn small_samples_count() {
    let source = MediaSource::new();
    let buffer = source.add_buffer(StreamParser::Mp4(Default::default()));
    source.append(buffer, fragmented().into()).unwrap();
    let start = Instant::now();
    for _ in 0..4 {
        let fragment = [boxed(b"moof", &[&{
            boxed(b"traf", &[
                &boxed(b"tfhd", &[&numbers(&[0x10, 1, 1])]),
                &boxed(b"trun", &[&numbers(&[1, 1 << 16, 76])]),
            ])
        }]), boxed(b"mdat", &[&[0; 1 << 16]])]
        .concat();
        source.append(buffer, fragment.into()).unwrap();
    }
    assert!(source.bytes() > 4 << 20, "{}", source.bytes());
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

#[test]
fn stretch_at_low_rates() {
    let mut out: Vec<Frame> = Vec::new();
    let start = Instant::now();
    Stretch::new(1).push(&[[0.0; 2]; 100], 2.0, &mut out);
    assert!(start.elapsed() < Duration::from_secs(1));
}

/// Damages the files of the other tests in all kinds of ways. By hand, in release mode with
/// overflow checks: `FUZZ_SECONDS=300 cargo test --release fuzz -- --ignored --nocapture`.
mod fuzz {
    use std::collections::BTreeMap;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::*;
    use crate::decode;
    use crate::format::Kind;
    use crate::source::{Cursor, Next};

    /// The most memory that was in use since the last call, in bytes. Only on Linux.
    fn most_memory() -> usize {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let _ = std::fs::write("/proc/self/clear_refs", "5");
        let line = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
        let number = line.and_then(|line| line.split_whitespace().next()?.parse::<usize>().ok());
        number.unwrap_or(0) << 10
    }

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = self.0;
            mixed = (mixed ^ mixed >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ mixed >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
            mixed ^ mixed >> 31
        }
        fn below(&mut self, end: usize) -> usize {
            (self.next() % end.max(1) as u64) as usize
        }
    }

    fn mutate(data: &mut Vec<u8>, random: &mut Random) {
        const ODD: [u64; 10] = [
            0, 1, 0x7f, 0x80, 0xff, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff, i64::MAX as u64, u64::MAX,
        ];
        for _ in 0..1 + random.below(8) {
            if data.is_empty() {
                return;
            }
            // The structure is at the start or the end, and most of the rest is samples.
            let at = match random.below(4) {
                0 => random.below(data.len()),
                1 => data.len() - 1 - random.below(data.len().min(3000)),
                _ => random.below(data.len().min(1500)),
            };
            match random.below(8) {
                0 | 1 => data[at] = random.next() as u8,
                2 => data[at] ^= 1 << random.below(8),
                3 | 4 => {
                    let size = [1, 2, 4, 8][random.below(4)];
                    let value = ODD[random.below(ODD.len())].wrapping_add(random.below(3) as u64);
                    let bytes =
                        if random.below(3) == 0 { value.to_le_bytes() } else { value.to_be_bytes() };
                    let from = if random.below(2) == 0 { 8 - size } else { 0 };
                    let end = (at + size).min(data.len());
                    data[at..end].copy_from_slice(&bytes[from..from + end - at]);
                },
                5 => {
                    let end = (at + 1 + random.below(64)).min(data.len());
                    data.drain(at..end);
                },
                6 => {
                    let end = (at + 1 + random.below(200)).min(data.len());
                    let part = data[at..end].to_vec();
                    let to = random.below(data.len());
                    data.splice(to..to, part);
                },
                _ if random.below(8) == 0 => data.truncate(at),
                _ => data[at] = data[at].wrapping_add(1),
            }
        }
    }

    /// Ogg pages with a wrong sum are skipped, so damage in them would not get far.
    fn repair_ogg(data: &mut [u8]) {
        let mut at = 0;
        while let Some(found) = data[at..].windows(4).position(|window| window == b"OggS") {
            at += found;
            let Some(&count) = data.get(at + 26) else { return };
            let Some(lacing) = data.get(at + 27..at + 27 + usize::from(count)) else { return };
            let end = at + 27 + lacing.len() + lacing.iter().map(|size| usize::from(*size)).sum::<usize>();
            let Some(page) = data.get_mut(at..end) else { return };
            page[22..26].fill(0);
            let sum = page.iter().fold(0u32, |sum, byte| {
                (0..8).fold(sum ^ u32::from(*byte) << 24, |sum, _| {
                    if sum >> 31 == 1 { sum << 1 ^ 0x04c1_1db7 } else { sum << 1 }
                })
            });
            page[22..26].copy_from_slice(&sum.to_le_bytes());
            at = end;
        }
    }

    fn stream(name: &str, data: &[u8], random: &mut Random) {
        let source = MediaSource::new();
        let webm = name.ends_with("webm");
        let parser = if webm {
            StreamParser::WebM(Default::default())
        } else if random.below(2) == 0 {
            StreamParser::Mp4(mp4::Stream::file())
        } else {
            StreamParser::Mp4(Default::default())
        };
        let buffer = source.add_buffer(parser);
        source.set_sequence(buffer, random.below(4) == 0);
        let mut rest = data;
        while !rest.is_empty() {
            let (part, after) = rest.split_at((1 + random.below(40_000)).min(rest.len()));
            rest = after;
            if source.append(buffer, Bytes::copy_from_slice(part)).is_err() {
                source.abort(buffer);
            }
        }
        source.set_ended(true);
        source.remove(buffer, 0.3..0.4);
        let _ = (source.buffered_by_all(), source.end(), source.ahead(0));
        for kind in [Kind::Audio, Kind::Video] {
            let mut cursor = Cursor::default();
            let mut video = None;
            let (mut pictures, mut sound) = (Vec::new(), Default::default());
            let mut audio = None;
            for _ in 0..40 {
                let Next::Sample(track, sample) = source.next(kind, &mut cursor) else { break };
                if kind == Kind::Video {
                    if video.is_none() {
                        video = decode::video(&track, true).ok();
                    }
                    let Some(decoder) = &mut video else { break };
                    let _ = decoder.decode(&sample, &mut pictures);
                    pictures.clear();
                } else {
                    if audio.is_none() {
                        audio = decode::audio(&track).ok();
                    }
                    let Some(decoder) = &mut audio else { break };
                    let _ = decoder.decode(&sample, &mut sound);
                }
            }
        }
    }

    #[test]
    #[ignore]
    fn fuzz() {
        static PANICS: Mutex<BTreeMap<String, (u64, u64)>> = Mutex::new(BTreeMap::new());
        static NOW: AtomicU64 = AtomicU64::new(0);
        let variable = |name: &str| std::env::var(name).ok().and_then(|text| text.parse::<u64>().ok());
        std::panic::set_hook(Box::new(|info| {
            let place = format!("{}: {info}", std::thread::current().name().unwrap_or(""));
            let place: String = place.chars().take(300).collect();
            let mut panics = PANICS.lock().unwrap();
            panics.entry(place).or_insert((NOW.load(Relaxed), 0)).1 += 1;
        }));
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/files/");
        let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(folder)
            .unwrap()
            .map(|file| file.unwrap().path())
            .map(|path| {
                (path.file_name().unwrap().to_str().unwrap().to_owned(), std::fs::read(&path).unwrap())
            })
            .collect();
        files.push(("made.flac".into(), flac(12)));
        files.sort();
        std::thread::spawn(|| {
            let (mut last, mut since) = (0, Instant::now());
            loop {
                std::thread::sleep(Duration::from_millis(200));
                let now = NOW.load(Relaxed);
                if now != last {
                    (last, since) = (now, Instant::now());
                } else if since.elapsed() > Duration::from_secs(20) {
                    eprintln!("seed {now} does not end");
                    std::process::abort();
                }
            }
        });
        let only = variable("FUZZ_SEED");
        let mut seed = only.unwrap_or(variable("FUZZ_FROM").unwrap_or(1));
        let start = Instant::now();
        let time = Duration::from_secs(variable("FUZZ_SECONDS").unwrap_or(10));
        let first = seed;
        while start.elapsed() < time {
            NOW.store(seed, Relaxed);
            let mut random = Random(seed);
            let (name, original) = &files[random.below(files.len())];
            let mut data = original.clone();
            mutate(&mut data, &mut random);
            if name.ends_with("ogg") && random.below(4) > 0 {
                repair_ogg(&mut data);
            }
            most_memory();
            let begun = Instant::now();
            let whole = random.below(2) == 0 || !(name.contains("mp4") || name.contains("webm"));
            let _ = catch_unwind(AssertUnwindSafe(|| {
                if whole {
                    let _ = decode_file(data.into(), 48_000);
                } else {
                    stream(name, &data, &mut random);
                }
            }));
            let took = begun.elapsed();
            if took > Duration::from_secs(2) {
                eprintln!("seed {seed} {name} whole {whole}: {took:?}");
            }
            let most = most_memory();
            if most > 500 << 20 {
                eprintln!("seed {seed} {name} whole {whole}: {} MB", most >> 20);
            }
            if only.is_some() {
                break;
            }
            seed += 1;
        }
        eprintln!("{} files", seed - first);
        for (place, (seed, count)) in PANICS.lock().unwrap().iter() {
            eprintln!("{count} times, first seed {seed}: {place}");
        }
    }
}
