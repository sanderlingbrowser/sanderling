#[path = "../../../calls/tests/common/mod.rs"]
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver as Events, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use common::{BAD, FakeNetwork, PERFECT, Quality, config};
use sanderling_calls::{
    Calls, Change, ConnectionState, Direction, Encoding, Event, OfferOptions, Peer, SdpType, TransceiverId,
};
use servo_base::generic_channel::GenericSharedMemory;
use servo_media::streams::MediaStreamType;

use super::buffer::{Buffer, Decode, PIECE};
use super::*;
use crate::decode::{Failed, Picture, Sound};
use crate::format::Micros;
use crate::track::{Feed, Frame, Listener, Live, LiveSound};

/// Its sound is a tone of 200 Hz that goes on over the packets, and its guesses are silence.
struct Tone {
    decoded: usize,
}

impl Decode for Tone {
    fn decode(&mut self, data: &Bytes, out: &mut Sound) -> Result<(), Failed> {
        let start = u64::from_be_bytes(data[..8].try_into().unwrap());
        self.decoded += 1;
        out.samples.clear();
        for at in start..start + 960 {
            let value = (at as f32 / 240.0 * std::f32::consts::TAU).sin() * 0.5;
            out.samples.extend([value, value]);
        }
        Ok(())
    }

    fn conceal(&mut self, missing: Micros, _: Option<&Bytes>, out: &mut Sound) -> Result<(), Failed> {
        out.samples.clear();
        out.samples.resize((missing * 48 / 1000) as usize * 2, 0.0);
        Ok(())
    }
}

/// Packets that come at these times, in milliseconds, or not at all.
fn play(came: impl Fn(u64) -> Option<u64>, length: u64) -> (Buffer, Vec<f32>) {
    let start = Instant::now();
    let mut packets: Vec<_> =
        (0..length / 20).filter_map(|number| Some((came(number)?, number))).collect();
    packets.sort_unstable();
    let mut packets = packets.into_iter().peekable();
    let (mut buffer, mut decoder) = (Buffer::new(), Tone { decoded: 0 });
    let (mut all, mut out) = (Vec::new(), Vec::new());
    for now in (0..length).step_by(10) {
        while let Some((at, number)) = packets.next_if(|(at, _)| *at <= now) {
            let time = number * 960;
            let data = Bytes::copy_from_slice(&time.to_be_bytes());
            let captured = Duration::from_millis(5000 + number * 20);
            buffer.push(start + Duration::from_millis(at), time, data, Some(captured));
        }
        buffer.pull(&mut decoder, &mut out);
        assert_eq!(out.len(), PIECE);
        all.extend(out.iter().map(|frame| frame[0]));
    }
    (buffer, all)
}

fn silent(sound: &[f32]) -> usize {
    sound.chunks(48).filter(|part| part.iter().all(|sample| *sample == 0.0)).count()
}

#[test]
fn even_packets_become_even_sound() {
    let (buffer, sound) = play(|number| Some(number * 20 + 3), 4000);
    let begin = sound.iter().position(|sample| *sample != 0.0).unwrap();
    assert!(begin <= 48 * 60, "{begin}");
    assert_eq!(silent(&sound[begin..]), 0);
    // Without steps, as nothing was left out or stretched.
    let largest = sound[begin..].windows(2).map(|two| (two[1] - two[0]).abs()).fold(0.0, f32::max);
    assert!(largest < 0.014, "{largest}");
    assert_eq!(buffer.stats.removed + buffer.stats.inserted, 0);
    // What is heard was made about as long ago as it has waited.
    let moment = buffer.moment().unwrap();
    assert!((8.93..8.98).contains(&moment), "{moment}");
}

#[test]
fn it_waits_longer_when_packets_come_late() {
    // Every fifth one takes 90 ms longer.
    let late = |number: u64| Some(number * 20 + if number % 5 == 3 { 90 } else { 0 });
    let (buffer, sound) = play(late, 8000);
    let second_half = &sound[48 * 4000..];
    println!("{:?}", buffer.stats);
    assert!(silent(second_half) <= 10, "{} ms", silent(second_half));
    let behind = 13.0 - buffer.moment().unwrap();
    assert!((0.08..0.25).contains(&behind), "{behind}");
}

#[test]
fn it_catches_up_after_a_stall() {
    // Nothing for half a second, and then all at once.
    let stall = |number: u64| Some(if (50..75).contains(&number) { 1500 } else { number * 20 });
    let (buffer, sound) = play(stall, 14_000);
    assert!(buffer.stats.removed > 48 * 300, "{:?}", buffer.stats);
    let behind = 19.0 - buffer.moment().unwrap();
    assert!(behind < 0.2, "{behind}");
    assert_eq!(silent(&sound[48 * 3000..]), 0);
}

#[test]
fn gaps_and_pauses_do_not_add_up() {
    let lost = |number: u64| (number % 10 != 4).then_some(number * 20);
    let (buffer, _) = play(lost, 5000);
    assert!(buffer.stats.concealments >= 20, "{:?}", buffer.stats);
    assert!(10.0 - buffer.moment().unwrap() < 0.12);
    // The other side sends nothing while it is silent.
    let pauses = |number: u64| (number % 100 < 50).then_some(number * 20);
    let (buffer, sound) = play(pauses, 8900);
    assert!((13.9 - buffer.moment().unwrap()) < 0.12, "{:?}", buffer.moment());
    assert!(silent(&sound) < 4300);
}

/// The clock of the other side jumps after it was held up, by any number of samples.
#[test]
fn sound_goes_on_after_a_jump() {
    for jump in [1, 60, 119, 120, 121, 900, 4860, 5767, 47_990] {
        let start = Instant::now();
        let (mut buffer, mut decoder) = (Buffer::new(), Tone { decoded: 0 });
        let mut out = Vec::new();
        for now in 0..600u64 {
            if now % 2 == 0 {
                let number = now / 2;
                let time = number * 960 + if number >= 50 { jump } else { 0 };
                let data = Bytes::copy_from_slice(&time.to_be_bytes());
                buffer.push(start + Duration::from_millis(now * 10), time, data, None);
            }
            buffer.pull(&mut decoder, &mut out);
        }
        // The longest gap is filled in, and what came meanwhile still waits at the end.
        assert!(decoder.decoded > 260, "{jump}: {} of 300, {:?}", decoder.decoded, buffer.stats);
    }
}

struct Side {
    peer: Peer,
    media: CallMedia,
    events: Events<Event>,
    is_connected: bool,
    _calls: Calls,
}

fn side(network: &FakeNetwork, ip: &str) -> Side {
    let mut calls = network.calls(ip);
    let media = CallMedia::default();
    let (sender, events) = channel();
    let ears = media.clone();
    let peer = calls.peer(&config(), move |event| {
        if let Some(event) = ears.hear(event) {
            let _ = sender.send(event);
        }
    });
    Side { peer: peer.unwrap(), media, events, is_connected: false, _calls: calls }
}

/// Passes on candidates until something has happened.
fn wait(sides: &mut [Side; 2], what: &str, mut done: impl FnMut(&mut [Side; 2]) -> bool) {
    let start = Instant::now();
    while !done(sides) {
        assert!(start.elapsed() < Duration::from_secs(20), "waited too long: {what}");
        for index in 0..2 {
            while let Ok(event) = sides[index].events.try_recv() {
                match event {
                    Event::IceCandidate(candidate) => {
                        sides[1 - index].peer.add_candidate(candidate.as_ref()).unwrap();
                    },
                    Event::Connection(ConnectionState::Connected) => sides[index].is_connected = true,
                    _ => {},
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn negotiate(sides: &mut [Side; 2]) {
    let offer = sides[0].peer.create_offer(OfferOptions::default()).unwrap();
    sides[0].peer.set_local(Some(SdpType::Offer), &offer).unwrap();
    sides[1].peer.set_remote(SdpType::Offer, &offer).unwrap();
    let answer = sides[1].peer.create_answer().unwrap();
    sides[1].peer.set_local(Some(SdpType::Answer), &answer).unwrap();
    let changes = sides[0].peer.set_remote(SdpType::Answer, &answer).unwrap();
    assert!(changes.iter().any(|change| matches!(change, Change::SignalingState(_))));
}

fn frame(width: u32, height: u32, number: u32) -> Frame {
    let mut pixels = vec![128; crate::decode::picture_size(width, height)];
    for y in 0..height {
        for x in 0..width {
            let value = (x + y + number * 4) % 200 + 20;
            pixels[(y * width + x) as usize] = value as u8;
        }
    }
    let pixels = GenericSharedMemory::from_bytes(&pixels);
    Frame { picture: Picture::new(0, width, height, pixels, Default::default()).unwrap(), rotation: 90 }
}

/// A camera or a microphone that is made up.
fn pretend(kind: MediaStreamType, size: (u32, u32)) -> StreamTrack {
    let over = Arc::new(Mutex::new(false));
    let ends = over.clone();
    let (track, feed) = StreamTrack::new(kind, move || *lock(&ends) = true);
    std::thread::spawn(move || {
        let (start, mut number) = (Instant::now(), 0);
        while !*lock(&over) {
            give(&feed, kind, size, number);
            number += 1;
            let pause = if kind == MediaStreamType::Audio { 10 } else { 33 };
            let next = start + Duration::from_millis(pause) * number;
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    track
}

fn give(feed: &Feed, kind: MediaStreamType, (width, height): (u32, u32), number: u32) {
    match kind {
        MediaStreamType::Video => feed.picture(frame(width, height, number)),
        MediaStreamType::Audio => {
            let sample = |at: u32| (at as f32 / 100.0 * std::f32::consts::TAU).sin() * 0.3;
            let samples = (0..480).map(|at| [sample(number * 480 + at); 2]).collect();
            feed.sound(LiveSound { time: i64::from(number) * 10_000, samples });
        },
    }
}

#[derive(Clone, Default)]
struct Seen {
    pictures: Arc<AtomicUsize>,
    size: Arc<Mutex<(u32, u32, u16)>>,
    /// Pieces of sound that were loud.
    loud: Arc<AtomicUsize>,
}

fn watch(track: &StreamTrack) -> (Seen, Listener) {
    let seen = Seen::default();
    let ours = seen.clone();
    let listener = track.listen(move |live| match live {
        Live::Picture(frame) => {
            ours.pictures.fetch_add(1, Ordering::Relaxed);
            *lock(&ours.size) = (frame.picture.width, frame.picture.height, frame.rotation);
        },
        Live::Sound(sound) => {
            if send::level(&sound.samples) > 0.1 {
                ours.loud.fetch_add(1, Ordering::Relaxed);
            }
        },
        Live::Ended => {},
    });
    (seen, listener)
}

/// A connection with sound and pictures from the first side to the second.
struct Call {
    sides: [Side; 2],
    ids: [TransceiverId; 2],
    senders: [Sender; 2],
    receivers: [Receiver; 2],
    tracks: [StreamTrack; 2],
    unmuted: Arc<AtomicUsize>,
}

const KINDS: [MediaStreamType; 2] = [MediaStreamType::Audio, MediaStreamType::Video];

fn call(quality: Quality, size: (u32, u32), encodings: &[Encoding]) -> Call {
    let network = FakeNetwork::new(quality);
    let mut sides = [side(&network, "10.0.0.1"), side(&network, "10.0.0.2")];
    let ids = KINDS.map(|kind| {
        let kind = kind_of(kind);
        let encodings = if kind == Kind::Video { encodings } else { &[] };
        let streams = ["both".to_owned()];
        let peer = &mut sides[0].peer;
        peer.add_transceiver(kind, Direction::SendOnly, Some(kind.as_str()), &streams, encodings).unwrap()
    });
    negotiate(&mut sides);
    let senders = KINDS.map(|kind| {
        let sender = sides[0].media.sender(kind, sides[0].peer.handle());
        sender.set_track(Some(pretend(kind, size)));
        sender
    });
    let unmuted = Arc::new(AtomicUsize::new(0));
    let theirs: Vec<_> = sides[1].peer.transceivers().map(|t| (t.kind, t.mid.clone())).collect();
    let [one, two] = KINDS.map(|kind| {
        let count = unmuted.clone();
        let media = &sides[1].media;
        let (receiver, track) = media.receiver(kind, sides[1].peer.handle(), move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let mid = theirs.iter().find(|(known, _)| *known == kind_of(kind)).unwrap().1.clone();
        media.set_receiver(&receiver, mid, Some("both"));
        (receiver, track)
    });
    for (sender, id) in senders.iter().zip(ids) {
        let transceiver = sides[0].peer.transceiver(id).unwrap();
        sender.set(sides[0].peer.sending(id), &transceiver.encodings);
    }
    Call { sides, ids, senders, receivers: [one.0, two.0], tracks: [one.1, two.1], unmuted }
}

/// Whether pictures of this size come from ones with the full size. A computer or a network that is too
/// slow gets smaller ones on purpose, in the same shape, and the sender counts these changes.
fn fits(size: (u32, u32), full: (u32, u32), sent: &send::Sent) -> bool {
    let shape = (f64::from(size.0) * f64::from(full.1)) / (f64::from(size.1) * f64::from(full.0));
    size == full || sent.size_changes > 0 && size < full && (shape - 1.0).abs() < 0.04
}

#[test]
fn sound_and_pictures_go_through_a_bad_network() {
    let mut call = call(BAD, (320, 240), &[]);
    let (sound, _one) = watch(&call.tracks[0]);
    let (pictures, _two) = watch(&call.tracks[1]);
    wait(&mut call.sides, "pictures and sound", |_| {
        pictures.pictures.load(Ordering::Relaxed) > 90 && sound.loud.load(Ordering::Relaxed) > 300
    });
    let (width, height, rotation) = *lock(&pictures.size);
    assert_eq!(call.unmuted.load(Ordering::Relaxed), 2);
    let (heard, seen) = (call.receivers[0].stats(), call.receivers[1].stats());
    let (source, sent) = call.senders[1].stats();
    println!("{width}x{height}\n{heard:?}\n{seen:?}\n{source:?}\n{sent:?}");
    assert_eq!((source.size, sent.len(), rotation), (Some((240, 320)), 1, 90));
    let full = (320, 240);
    assert!(fits((width, height), full, &sent[0]) && fits(sent[0].size.unwrap(), full, &sent[0]));
    let (height, width) = seen.size.unwrap();
    assert!(fits((width, height), full, &sent[0]));
    // After a picture that is lost for good, the others are left out until a key picture comes. That
    // takes less than a second, in which there are 30, but how often it happens is chance.
    assert!(seen.decoded > 90 && seen.dropped < seen.decoded);
    assert!(seen.dropped <= 30 * (seen.key_frames_wanted + 1));
    assert!(heard.audio_energy > 0.05 && heard.sound.silent < heard.sound.given / 2);
    // The sender counts a picture only after it has gone out.
    assert!(sent[0].frames + 1 >= seen.decoded);

    // Another track goes on in place of the first, of another shape.
    call.senders[1].set_track(Some(pretend(MediaStreamType::Video, (200, 100))));
    let sender = &call.senders[1];
    wait(&mut call.sides, "the other track", |_| {
        let (width, height, rotation) = *lock(&pictures.size);
        fits((width, height), (200, 100), &sender.stats().1[0]) && rotation == 90
    });

    // Without a track, nothing comes.
    call.senders[0].set_track(None);
    std::thread::sleep(Duration::from_millis(700));
    let before = sound.loud.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(sound.loud.load(Ordering::Relaxed), before);

    let [_, receiver] = call.receivers;
    drop(receiver);
    assert!(call.tracks[1].has_ended());
}

#[test]
fn still_pictures_come_when_asked_for() {
    let mut call = call(PERFECT, (160, 120), &[]);
    let (track, feed) = StreamTrack::new(MediaStreamType::Video, || {});
    call.senders[1].set_track(Some(track));
    wait(&mut call.sides, "a connection", |sides| sides[0].is_connected);
    // Only one, which nothing follows.
    feed.picture(frame(200, 100, 0));
    let (seen, _listener) = watch(&call.tracks[1]);
    wait(&mut call.sides, "it", |_| lock(&seen.size).0 == 200);
    let mid = call.sides[1].peer.transceivers().nth(1).unwrap().mid.clone().unwrap();
    let before = call.receivers[1].stats().key_frames;
    std::thread::sleep(Duration::from_millis(300));
    call.sides[1].peer.handle().request_key_frame(mid, None);
    wait(&mut call.sides, "a key picture", |_| call.receivers[1].stats().key_frames > before);
}

#[test]
fn several_sizes_are_encoded() {
    let encoding = |rid: &str, by| Encoding {
        rid: Some(rid.into()),
        scale_down_by: Some(by),
        ..Encoding::default()
    };
    let mut call = call(PERFECT, (640, 480), &[encoding("q", 4.0), encoding("f", 1.0)]);
    // The other side of these tests takes only one, so the answer is changed.
    let id = call.ids[1];
    let mut sending = call.sides[0].peer.sending(id).unwrap();
    sending.rids = vec!["q".into(), "f".into()];
    let mut encodings = [encoding("q", 4.0), encoding("f", 1.0)];
    call.senders[1].set(Some(sending.clone()), &encodings);
    call.sides[0].media.hear(Event::Bitrate(3_000_000));
    let sent = |call: &Call| call.senders[1].stats().1;
    let sender = &call.senders[1];
    wait(&mut call.sides, "both", |sides| {
        // The real estimate is lower at first.
        sides[0].media.hear(Event::Bitrate(3_000_000));
        let sent = sender.stats().1;
        // A computer that is too slow sends smaller ones, and says so.
        sent.len() == 2
            && sent.iter().zip([(160, 120), (640, 480)]).all(|(sent, full)| {
                sent.frames > 20 && (sent.size == Some(full) || sent.limited_by != "none")
            })
    });
    // One is switched off, and the other goes on.
    encodings[1].active = false;
    call.senders[1].set(Some(sending), &encodings);
    wait(&mut call.sides, "the end of one", |_| !sender.stats().1[1].active);
    let before = sent(&call)[1].frames;
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(sent(&call)[1].frames, before);
    assert!(sent(&call)[0].frames > 20);
}

#[test]
fn little_room_makes_pictures_smaller() {
    let mut call = call(PERFECT, (640, 480), &[]);
    let (seen, _listener) = watch(&call.tracks[1]);
    wait(&mut call.sides, "pictures", |_| lock(&seen.size).0 == 640);
    call.sides[0].media.hear(Event::Bitrate(120_000));
    let sender = &call.senders[1];
    wait(&mut call.sides, "smaller ones", |sides| {
        // The real estimate goes on growing.
        sides[0].media.hear(Event::Bitrate(120_000));
        (100..640).contains(&lock(&seen.size).0)
    });
    assert_eq!(sender.stats().1[0].limited_by, "bandwidth");
}
