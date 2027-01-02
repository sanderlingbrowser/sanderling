//! Random and broken input: nothing may panic, hang or fill the memory.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;

use common::*;
use sanderling_calls::relay::{FromRelay, Options, Relay, ToRelay};
use sanderling_calls::*;

fn mutate(data: &mut Vec<u8>, dice: &mut Dice) {
    for _ in 0..=dice.below(6) {
        let length = data.len().max(1);
        let at = dice.below(length);
        match dice.below(6) {
            0 if at < data.len() => data[at] = dice.next() as u8,
            1 if at < data.len() => data[at] ^= 1 << dice.below(8),
            2 => data.truncate(at),
            3 if at < data.len() => _ = data.remove(at),
            4 => data.insert(at.min(data.len()), dice.next() as u8),
            _ if at < data.len() => {
                let part = data[at..(at + dice.below(40)).min(data.len())].to_vec();
                let to = dice.below(data.len());
                data.splice(to..to, part);
            }
            _ => {}
        }
    }
}

/// Changes, doubles, drops and swaps whole lines, and what is in them.
fn mutate_text(text: &str, dice: &mut Dice) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    for _ in 0..=dice.below(5) {
        let at = dice.below(lines.len().max(1));
        if at >= lines.len() {
            break;
        }
        match dice.below(6) {
            0 => _ = lines.remove(at),
            1 => lines.insert(at, lines[dice.below(lines.len())].clone()),
            2 => {
                let other = dice.below(lines.len());
                lines.swap(at, other);
            }
            3 => {
                let words: Vec<_> = lines[at].split(' ').map(str::to_owned).collect();
                let numbers = [
                    "0",
                    "-1",
                    "65535",
                    "4294967296",
                    "é",
                    "",
                    "99999999999999999999",
                ];
                let place = dice.below(words.len());
                let mut words = words;
                words[place] = numbers[dice.below(numbers.len())].to_owned();
                lines[at] = words.join(" ");
            }
            _ => {
                let mut bytes = lines[at].clone().into_bytes();
                mutate(&mut bytes, dice);
                lines[at] = String::from_utf8_lossy(&bytes).into_owned();
            }
        }
    }
    lines.iter().map(|line| format!("{line}\r\n")).collect()
}

fn describe(peer: &mut Peer) -> String {
    peer.add_track(Kind::Audio, "sound", &["s".into()]).unwrap();
    let encodings = ["a", "b"].map(|rid| Encoding {
        rid: Some(rid.into()),
        ..Default::default()
    });
    peer.add_transceiver(Kind::Video, Direction::SendRecv, Some("p"), &[], &encodings)
        .unwrap();
    peer.create_channel(ChannelOptions::default()).unwrap();
    peer.set_local(None, "").unwrap();
    peer.local_description(true).unwrap().sdp
}

fn broken_descriptions_do_no_harm() {
    let network = FakeNetwork::new(PERFECT);
    let mut calls = [network.calls("10.0.0.1"), network.calls("10.0.0.2")];
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let (mut taken, mut connected) = (0, 0);
    for turn in 0..400 {
        let (sender, events) = channel();
        let mut a = calls[0].peer(&config(), |_| {}).unwrap();
        let mut b = calls[1]
            .peer(&config(), move |event| _ = sender.send(event))
            .unwrap();
        let offer = describe(&mut a);
        b.add_track(Kind::Video, "mine", &[]).unwrap();
        let broken = if turn % 8 == 0 {
            offer.clone()
        } else {
            mutate_text(&offer, &mut dice)
        };
        let candidate = format!("{} candidate:1 1 udp 1 10.0.0.1 5 typ host", turn % 3);
        _ = b.add_candidate(Some(&IceCandidate {
            candidate: mutate_text(&candidate, &mut dice),
            mid: Some("0".into()),
            line: None,
            username_fragment: None,
        }));
        if b.set_remote(SdpType::Offer, &broken).is_err() {
            assert_eq!(b.state, SignalingState::Stable);
            continue;
        }
        taken += 1;
        let answer = b.create_answer().unwrap();
        b.set_local(None, "").unwrap();
        let answer = if turn % 4 < 2 {
            answer
        } else {
            mutate_text(&answer, &mut dice)
        };
        if a.set_remote(SdpType::Answer, &answer).is_ok() {
            connected += 1;
            // And once more with what came of it.
            if let Ok(offer) = b.create_offer(OfferOptions::default()) {
                b.set_local(None, "").unwrap();
                _ = a.set_remote(SdpType::Offer, &mutate_text(&offer, &mut dice));
                _ = a
                    .create_answer()
                    .map(|answer| b.set_remote(SdpType::Answer, &answer));
            }
        }
        b.close();
        // The thread is still there.
        let end = std::iter::from_fn(|| events.recv_timeout(Duration::from_secs(5)).ok());
        assert_eq!(end.last(), Some(Event::Closed));
    }
    assert!(taken > 100 && connected > 50, "{taken} {connected}");
}

fn broken_packets_do_not_end_a_call() {
    let (sender, sent) = channel();
    let (inboxes, inbox) = channel();
    // Between the two, so that it can add packets of its own.
    let calls = [0, 1].map(|index| {
        let (sender, inboxes) = (sender.clone(), inboxes.clone());
        Calls::start(move |inbox| {
            inboxes.send(inbox).unwrap();
            move |order| _ = sender.send((index, order))
        })
        .unwrap()
    });
    let inbox: Vec<Inbox> = inbox.iter().take(2).collect();
    let open = Arc::new(AtomicBool::new(false));
    let is_open = open.clone();
    std::thread::spawn(move || {
        let mut dice = Dice(0x0123_4567_89ab_cdef);
        let address = |index: usize| -> SocketAddr { ([10, 0, 0, index as u8 + 1], 4000).into() };
        let mut sockets = [0; 2];
        for (index, order) in sent {
            match order {
                ToRelay::Bind { socket, v6 } => {
                    if v6 {
                        inbox[index].received(FromRelay::Gone { socket });
                        continue;
                    }
                    sockets[index] = socket;
                    let address = address(index);
                    let (port, ip) = (address.port(), Some(address.ip()));
                    inbox[index].received(FromRelay::Bound {
                        socket,
                        port,
                        ip,
                        name: None,
                    });
                }
                ToRelay::Send { data, .. } => {
                    let to = 1 - index;
                    let give = |data| {
                        let from = address(index);
                        inbox[to].received(FromRelay::Received {
                            socket: sockets[to],
                            from,
                            data,
                        });
                    };
                    // What DTLS says before there are keys cannot be told from a forgery.
                    let is_handshake =
                        !is_open.load(Ordering::SeqCst) && (20..64).contains(&data[0]);
                    for _ in 0..3 {
                        let mut broken = data.clone();
                        mutate(&mut broken, &mut dice);
                        if !is_handshake {
                            give(broken);
                        }
                        give((0..dice.below(100)).map(|_| dice.next() as u8).collect());
                    }
                    give(data);
                }
                _ => {}
            }
        }
    });
    let mut pair = Pair::with(calls, &config());
    let id = pair.sides[0]
        .peer
        .add_track(Kind::Video, "picture", &[])
        .unwrap();
    let channel = pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    pair.negotiate(0);
    pair.wait("open", 20, |sides| {
        sides.iter().all(|side| !side.opened.is_empty())
    });
    open.store(true, Ordering::SeqCst);
    let sending = pair.sides[0].peer.sending(id).unwrap();
    for n in 0..100 {
        pair.sides[0]
            .peer
            .handle()
            .write(vp8(&sending.mid, sending.codecs[0].payload, n, 3000));
        pair.sides[0]
            .peer
            .handle()
            .send(channel, true, vec![n as u8; 3000])
            .unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    pair.wait("all of it", 20, |sides| {
        // `str0m` believes who a packet of sound or pictures is from before it checks that, so
        // forgeries make it lose some. It must notice, and go on.
        sides[1].messages.len() == 100
            && sides[1].media.last().is_some_and(|last| last.data[6] == 99)
    });
    for two in pair.sides[1].media.windows(2) {
        let [before, now] = [0, 1].map(|index| two[index].data[6]);
        assert!(
            now == before + 1 || !two[1].contiguous || two[1].key_frame,
            "{before} {now}"
        );
    }
    for (n, (_, _, data)) in pair.sides[1].messages.iter().enumerate() {
        assert_eq!(*data, vec![n as u8; 3000]);
    }
    assert!(
        pair.sides
            .iter()
            .all(|side| side.connection == ConnectionState::Connected)
    );
}

fn a_page_that_was_taken_over_does_no_harm() {
    let relay = Relay::start(Options {
        loopback_for_tests: true,
        ..Options::default()
    })
    .unwrap();
    let (sender, events) = channel();
    let page = relay.page(move |event| _ = sender.send(event));
    let mut dice = Dice(0xfeed_beef_0bad_cafe);
    let question = [&[0, 1, 0, 0, 0x21, 0x12, 0xa4, 0x42][..], &[7; 12]].concat();
    let texts = [
        "",
        "a",
        "..",
        "1f4712db-ea17-4bcf-a596-105139dfd8bf.local",
        "é.local",
        "[::1",
        "a b",
    ];
    for _ in 0..20_000 {
        let socket = dice.below(8) as u32;
        let to: SocketAddr = match dice.below(4) {
            0 => ([127, 0, 0, 1], dice.next() as u16).into(),
            1 => ([224, 0, 0, 251], 5353).into(),
            2 => ([0u16; 8], dice.next() as u16).into(),
            _ => ([0xffff, 0, 0, 0, 0, 0, 0, 1], 9).into(),
        };
        let text = texts[dice.below(texts.len())].to_owned();
        page.send(match dice.below(8) {
            0 => ToRelay::Bind {
                socket,
                v6: dice.below(2) == 0,
            },
            1 => ToRelay::Connect {
                socket,
                to,
                tls: (dice.below(2) == 0).then_some(text),
            },
            2 => ToRelay::Close { socket },
            3 if dice.below(100) == 0 => ToRelay::Resolve {
                query: socket,
                name: text,
            },
            4 => ToRelay::Took {
                bytes: dice.next() as usize,
            },
            _ => {
                let mut data = question.clone();
                mutate(&mut data, &mut dice);
                ToRelay::Send { socket, to, data }
            }
        });
    }
    // It can still be used, once it has got through all that.
    let mut is_there = false;
    for _ in 0..200 {
        page.send(ToRelay::Bind {
            socket: 99,
            v6: false,
        });
        std::thread::sleep(Duration::from_millis(50));
        is_there |= events
            .try_iter()
            .any(|event| matches!(event, FromRelay::Bound { socket: 99, .. }));
        if is_there {
            break;
        }
    }
    assert!(is_there);
}

/// All in one test, because it counts panics: connections catch their own.
#[test]
fn hostile_input_does_no_harm() {
    let panicked = Arc::new(AtomicUsize::new(0));
    let count = panicked.clone();
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        count.fetch_add(1, Ordering::SeqCst);
        before(info);
    }));
    broken_descriptions_do_no_harm();
    broken_packets_do_not_end_a_call();
    a_page_that_was_taken_over_does_no_harm();
    assert_eq!(panicked.load(Ordering::SeqCst), 0);
}
