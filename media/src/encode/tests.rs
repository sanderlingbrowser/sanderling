use std::time::Instant;

use super::*;
use crate::decode::live::{LiveAudio, LiveVideo};
use crate::decode::{Picture, Sound, tests::alone};
use crate::format::SECOND;

/// Something that moves, over a background with details, with a little noise.
fn scene(width: u32, height: u32, at: u32) -> RawPicture {
    let mut noise = at.wrapping_mul(7919) + 1;
    let mut pixels = Vec::with_capacity(Layout::Bgra.size(width, height));
    let (ball_x, ball_y) = ((at * 5) % width, height / 2);
    for y in 0..height {
        for x in 0..width {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let (from, to) = (x + at * 2, y + at / 2);
            let wave = ((from as f32 / 23.0).sin() * (to as f32 / 17.0).cos() * 60.0) as i32 + 110;
            let near = x.abs_diff(ball_x).pow(2) + y.abs_diff(ball_y).pow(2) < (height / 6).pow(2);
            let [blue, green, red] =
                if near { [40, 60, 220] } else { [wave, wave + 20, 140 - wave / 2] };
            let noise = (noise % 5) as i32 - 2;
            pixels.extend([blue, green, red].map(|value| (value + noise).clamp(0, 255) as u8));
            pixels.push(0);
        }
    }
    let pixels = GenericSharedMemory::from_vec(pixels);
    let pts = i64::from(at) * SECOND / 30;
    RawPicture { pts, width, height, layout: Layout::Bgra, pixels }
}

fn settings(codec: Codec, bitrate: u32) -> VideoSettings {
    VideoSettings { codec, bitrate, frame_rate: 30, scale_down: 1.0, by_processor: false }
}

fn codecs() -> Vec<Codec> {
    let codecs = [Codec::Vp8, Codec::H264];
    let codecs: Vec<Codec> = codecs.into_iter().filter(|codec| can_encode(*codec)).collect();
    if !codecs.contains(&Codec::H264) {
        println!("No encoder for H.264 here");
        assert_ne!(std::env::consts::OS, "macos");
    }
    codecs
}

/// How close the brightness of a decoded picture is to that of the scene, in dB.
fn quality(raw: &RawPicture, decoded: &Picture) -> f64 {
    let mut planes = Vec::new();
    picture::to_i420(raw, &mut planes);
    let count = (raw.width * raw.height) as usize;
    let pairs = planes[..count].iter().zip(&decoded.pixels[..count]);
    let sum: f64 = pairs.map(|(a, b)| f64::from(a.abs_diff(*b)).powi(2)).sum();
    10.0 * (255.0 * 255.0 * count as f64 / sum.max(1.0)).log10()
}

/// Each picture goes in, comes out, and is seen again at once, near to what it was.
#[test]
fn there_and_back() {
    let _alone = alone();
    for codec in codecs() {
        let mut encoder = video_encoder(&settings(codec, 600_000)).unwrap();
        let mut decoder = LiveVideo::new(codec, true).unwrap();
        let (mut bytes, mut worst, mut time) = (0, f64::MAX, 0.0);
        for at in 0..90 {
            let raw = scene(320, 180, at);
            let mut encoded = Vec::new();
            let start = Instant::now();
            encoder.encode(&raw, at == 50, &mut encoded).unwrap();
            time += start.elapsed().as_secs_f64();
            assert_eq!(encoded.len(), 1, "{codec:?} at {at}");
            let encoded = &encoded[0];
            assert_eq!((encoded.pts, encoded.width, encoded.height), (raw.pts, 320, 180));
            assert_eq!(encoded.key, at == 0 || at == 50, "{codec:?} at {at}");
            bytes += encoded.data.len();
            let mut pictures = Vec::new();
            decoder.decode(&encoded.data, encoded.pts, &mut pictures).unwrap();
            assert_eq!(pictures.len(), 1, "{codec:?} at {at} came late");
            let picture = &pictures[0];
            assert_eq!((picture.pts, picture.width, picture.height), (raw.pts, 320, 180));
            worst = worst.min(quality(&raw, picture));
        }
        let rate = bytes as f64 * 8.0 / 3.0;
        println!("{codec:?}: {rate:.0} bits/s, worst {worst:.1} dB, {:.1} ms each", time / 0.09);
        assert!((300_000.0..750_000.0).contains(&rate), "{codec:?}: {rate}");
        assert!(worst > 28.0, "{codec:?}: {worst}");
    }
}

#[test]
fn sizes_change() {
    let _alone = alone();
    for codec in codecs() {
        let mut encoder = video_encoder(&settings(codec, 500_000)).unwrap();
        let mut decoder = LiveVideo::new(codec, true).unwrap();
        let mut last = None;
        let steps = [
            ((320, 180), 1.0),
            ((321, 181), 1.0),
            ((640, 360), 2.0),
            ((640, 360), 3.7),
            ((50, 70), 1.0),
        ];
        for (step, ((width, height), scale_down)) in steps.into_iter().enumerate() {
            encoder.set(&VideoSettings { scale_down, ..settings(codec, 500_000) }).unwrap();
            for at in 0..3 {
                let raw = scene(width, height, step as u32 * 3 + at);
                let (mut encoded, mut pictures) = (Vec::new(), Vec::new());
                encoder.encode(&raw, false, &mut encoded).unwrap();
                let encoded = &encoded[0];
                let size = Some((encoded.width, encoded.height));
                assert_eq!(encoded.key, size != last, "{codec:?} step {step}");
                last = size;
                let wanted = encoded_size(
                    width,
                    height,
                    &VideoSettings { scale_down, ..settings(codec, 1) },
                );
                assert_eq!((encoded.width, encoded.height), wanted);
                decoder.decode(&encoded.data, raw.pts, &mut pictures).unwrap();
                assert_eq!((pictures[0].width, pictures[0].height), wanted);
            }
        }
    }
    let size = |width, height, scale_down| {
        let vp8 = VideoSettings { scale_down, ..settings(Codec::Vp8, 1) };
        encoded_size(width, height, &vp8)
    };
    assert_eq!(size(1280, 720, 2.0), (640, 360));
    assert_eq!(size(3, 3, 900.0), (1, 1));
    let (width, height) = size(8192, 4352, 1.0);
    assert!(u64::from(width) * u64::from(height) <= MOST_ENCODED && width > 4000);
}

/// When the network gets worse, less is sent within a second.
#[test]
fn bit_rate_changes() {
    let _alone = alone();
    for codec in codecs() {
        let mut encoder = video_encoder(&settings(codec, 1_500_000)).unwrap();
        let mut bits = [0.0f64; 9];
        for at in 0..270 {
            if at == 90 {
                encoder.set(&settings(codec, 150_000)).unwrap();
            } else if at == 180 {
                encoder.set(&settings(codec, 1_500_000)).unwrap();
            }
            let mut encoded = Vec::new();
            encoder.encode(&scene(480, 270, at), false, &mut encoded).unwrap();
            assert!(encoded.iter().all(|picture| picture.key == (at == 0)), "{codec:?} at {at}");
            bits[at as usize / 30] +=
                encoded.iter().map(|p| p.data.len() as f64 * 8.0).sum::<f64>();
        }
        println!("{codec:?}: {bits:.0?}");
        assert!(bits[1] > 700_000.0 && bits[8] > 700_000.0);
        assert!(bits[4] < 220_000.0 && bits[5] < 220_000.0);
    }
}

#[test]
fn layouts() {
    let mut picture = scene(35, 21, 3);
    let mut from_bgra = Vec::new();
    picture::to_i420(&picture, &mut from_bgra);
    assert_eq!(from_bgra.len(), Layout::I420.size(35, 21));
    let (luma, colors) = from_bgra.split_at(35 * 21);
    let (blue, red) = colors.split_at(18 * 11);
    let pairs = blue.iter().zip(red).flat_map(|(blue, red)| [*blue, *red]);
    let nv12 = luma.iter().copied().chain(pairs).collect();
    for (layout, pixels) in [(Layout::I420, from_bgra.clone()), (Layout::Nv12, nv12)] {
        (picture.layout, picture.pixels) = (layout, GenericSharedMemory::from_vec(pixels));
        let mut same = vec![1; 5];
        picture::to_i420(&picture, &mut same);
        assert_eq!(same, from_bgra);
    }
    // White, black, red, green and blue, from the tables of Rec. 601.
    for (bgra, wanted) in [
        ([255, 255, 255, 0], [235, 128, 128]),
        ([0, 0, 0, 255], [16, 128, 128]),
        ([0, 0, 255, 0], [82, 90, 240]),
        ([0, 255, 0, 0], [144, 54, 34]),
        ([255, 0, 0, 0], [41, 240, 110]),
    ] {
        let pixels = GenericSharedMemory::from_vec(bgra.repeat(9));
        let raw = RawPicture { pts: 0, width: 3, height: 3, layout: Layout::Bgra, pixels };
        let mut planes = Vec::new();
        picture::to_i420(&raw, &mut planes);
        for (at, wanted) in [(4, wanted[0]), (10, wanted[1]), (16, wanted[2])] {
            let value: u8 = planes[at];
            assert!(value.abs_diff(wanted) <= 1, "{bgra:?}: {planes:?}");
        }
    }
}

#[test]
fn nonsense_is_refused() {
    let _alone = alone();
    assert!(video_encoder(&settings(Codec::Vp9, 1000)).is_err());
    let endless = VideoSettings { scale_down: f64::NAN, ..settings(Codec::Vp8, 1000) };
    assert!(video_encoder(&endless).is_err());
    for codec in codecs() {
        let mut encoder = video_encoder(&settings(codec, 0)).unwrap();
        encoder
            .set(&VideoSettings {
                bitrate: u32::MAX,
                frame_rate: u32::MAX,
                scale_down: -1.0,
                ..settings(codec, 0)
            })
            .unwrap();
        let good = scene(64, 64, 0);
        for bad in [
            RawPicture { width: 0, ..good.clone() },
            RawPicture { width: 65, ..good.clone() },
            RawPicture { width: u32::MAX, height: u32::MAX, ..good.clone() },
            RawPicture { width: 1, height: 4096, layout: Layout::Nv12, ..good.clone() },
            RawPicture { pts: i64::MIN, ..good.clone() },
            RawPicture { layout: Layout::I420, ..good.clone() },
        ] {
            assert!(encoder.encode(&bad, false, &mut Vec::new()).is_err());
        }
        // Times that go back or jump are no reason to stop.
        for pts in [0, 5_000_000_000, 3, 3, -7] {
            let mut out = Vec::new();
            encoder.encode(&RawPicture { pts, ..good.clone() }, true, &mut out).unwrap();
            assert_eq!(out[0].pts, pts);
        }
    }
}

fn audio_settings(channels: u32, bitrate: u32) -> AudioSettings {
    AudioSettings { channels, bitrate, speech: true, fec: false, loss: 0, dtx: false }
}

/// 20 ms of a voice, more or less.
fn hum(channels: u32, at: usize) -> Vec<f32> {
    let sample = |at: usize| {
        let time = at as f32 / 48_000.0;
        let voice = 1.0 + (time * 25.0).sin();
        let tone = |hertz: f32| (time * hertz * std::f32::consts::TAU).sin();
        (tone(170.0) + 0.5 * tone(340.0) + 0.3 * tone(1190.0)) * voice * 0.15
    };
    let samples = (at * PACKET..(at + 1) * PACKET).map(sample);
    samples.flat_map(|value| vec![value; channels as usize]).collect()
}

/// Pulses at a pitch that glides, through a throat with two resonances, in syllables.
fn voice(count: usize) -> Vec<f32> {
    let (mut phase, mut states) = (0.0f32, [[0.0f32; 2]; 2]);
    let sample = |at: usize| {
        let time = at as f32 / 48_000.0;
        phase += (120.0 + 25.0 * (time * 4.0).sin()) / 48_000.0;
        let pulse = if phase >= 1.0 { 1.0 } else { 0.0 };
        phase %= 1.0;
        let mut value = pulse * (time * 17.0).sin().max(0.0).powi(2);
        for (state, hertz) in states.iter_mut().zip([600.0 + 200.0 * (time * 9.0).sin(), 1700.0]) {
            let near = 0.99;
            let turn = 2.0 * near * (hertz * std::f32::consts::TAU / 48_000.0).cos();
            let next = value + turn * state[0] - near * near * state[1];
            *state = [next, state[0]];
            value = next * 0.15;
        }
        value.clamp(-1.0, 1.0)
    };
    (0..count).map(sample).collect()
}

/// Compared with what was said, in dB. Our decoder and encoder hold back 312 samples.
fn likeness(said: &[f32], heard: &[f32], channels: usize) -> f64 {
    let heard = &heard[312 * channels..];
    let power: f64 = said[..heard.len()].iter().map(|value| f64::from(*value).powi(2)).sum();
    let wrong: f64 = said.iter().zip(heard).map(|(a, b)| f64::from(a - b).powi(2)).sum();
    10.0 * (power / wrong).log10()
}

#[test]
fn opus_there_and_back() {
    for (channels, bitrate) in [(1, 16_000), (1, 32_000), (2, 64_000), (2, 128_000)] {
        let mut encoder = audio_encoder(&audio_settings(channels, bitrate)).unwrap();
        let mut decoder = LiveAudio::new(channels).unwrap();
        let (mut said, mut heard, mut bytes) = (Vec::new(), Vec::new(), 0);
        let mut sound = Sound::default();
        for at in 0..150 {
            let samples = hum(channels, at);
            let packet = encoder.encode(&samples).unwrap().unwrap();
            bytes += packet.len();
            decoder.decode(&packet, &mut sound).unwrap();
            assert_eq!((sound.rate, sound.channels), (48_000, channels));
            assert_eq!(sound.samples.len(), samples.len());
            said.extend(samples);
            heard.extend_from_slice(&sound.samples);
        }
        let rate = f64::from(bytes as u32) * 8.0 / 3.0;
        let likeness = likeness(&said, &heard, channels as usize);
        println!("{channels} channels at {bitrate}: {rate:.0} bits/s, {likeness:.1} dB");
        assert!((0.5..1.2).contains(&(rate / f64::from(bitrate))), "{rate}");
        // Low rates keep how it sounds, not each wave.
        assert!(likeness > if bitrate < 20_000 { 2.0 } else { 8.0 }, "{likeness}");
    }
}

/// Gaps are filled with something like what was there, better with the packet after it.
#[test]
fn lost_sound() {
    let with_fec = AudioSettings { fec: true, loss: 20, ..audio_settings(1, 20_000) };
    let mut encoder = audio_encoder(&with_fec).unwrap();
    let said = voice(200 * PACKET);
    let packets: Vec<Bytes> =
        said.chunks(PACKET).map(|part| encoder.encode(part).unwrap().unwrap()).collect();
    // Only speech is repeated, and what comes first in a packet says whether it is that.
    let speech = packets.iter().filter(|packet| packet[0] >> 3 < 16).count();
    assert!(speech > 150, "{speech}");
    let mut results = Vec::new();
    for way in ["nothing lost", "with the next packet", "a guess"] {
        let mut decoder = LiveAudio::new(1).unwrap();
        let (mut heard, mut sound) = (Vec::new(), Sound::default());
        for (at, packet) in packets.iter().enumerate() {
            if at % 10 == 7 && way != "nothing lost" {
                let next = packets.get(at + 1).filter(|_| way != "a guess");
                decoder.conceal(20_000, next, &mut sound).unwrap();
            } else {
                decoder.decode(packet, &mut sound).unwrap();
            }
            assert_eq!(sound.samples.len(), PACKET);
            heard.extend_from_slice(&sound.samples);
        }
        // How loud each 5 ms of the lost packets are, in dB.
        let loudness = |sound: &[f32], delay: usize| -> Vec<f32> {
            let packets = sound[delay..].as_chunks::<PACKET>().0.iter().skip(7).step_by(10);
            let parts = packets.flat_map(|packet| packet.chunks(240));
            let power = parts.map(|part| part.iter().map(|value| value * value).sum::<f32>());
            power.map(|power| 10.0 * (power / 240.0 + 1e-6).log10()).collect()
        };
        let pairs = loudness(&said, 0).into_iter().zip(loudness(&heard, 312));
        let wrong: Vec<f32> = pairs.map(|(said, heard)| (said - heard).abs()).collect();
        results.push(wrong.iter().sum::<f32>() / wrong.len() as f32);
    }
    println!("{results:.1?} dB too loud or quiet");
    assert!(results[1] < results[0] + 3.0 && results[2] > results[1] + 3.0, "{results:?}");
    let mut sound = Sound::default();
    for (missing, count) in [(i64::MIN, 120), (0, 120), (47_000, 2160), (i64::MAX, 5760)] {
        LiveAudio::new(2).unwrap().conceal(missing, None, &mut sound).unwrap();
        assert_eq!(sound.samples.len(), count * 2);
    }
}

#[test]
fn silence_is_not_sent() {
    let mut encoder =
        audio_encoder(&AudioSettings { dtx: true, ..audio_settings(1, 32_000) }).unwrap();
    let mut count = |samples: fn(usize) -> Vec<f32>| {
        (0..100).filter(|at| encoder.encode(&samples(*at)).unwrap().is_some()).count()
    };
    let sent = count(|at| hum(1, at));
    assert!(sent > 95, "{sent} packets of sound");
    let sent = count(|_| vec![0.0; PACKET]);
    assert!(sent < 30, "{sent} packets of silence");
    assert!(encoder.encode(&[0.0; 5]).is_err());
    assert!(encoder.encode(&[f32::NAN; PACKET]).is_ok());
    // Another number of channels.
    encoder.set(&audio_settings(2, 40_000)).unwrap();
    assert!(encoder.encode(&hum(2, 0)).unwrap().is_some());
    assert!(encoder.set(&audio_settings(3, 40_000)).is_err());
}
