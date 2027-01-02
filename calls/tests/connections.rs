//! Two of our own connections with each other, through a bad network.

mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use sanderling_calls::*;

fn track(peer: &mut Peer, kind: Kind, name: &str) -> TransceiverId {
    peer.add_track(kind, name, &["stream".to_owned()]).unwrap()
}

fn number_of(peer: &Peer, id: TransceiverId, codec: CodecName) -> (Arc<str>, u8) {
    let sending = peer.sending(id).unwrap();
    let known = sending
        .codecs
        .iter()
        .find(|known| known.codec.name == codec)
        .unwrap();
    (sending.mid, known.payload)
}

#[test]
fn sound_and_pictures_arrive() {
    let mut pair = Pair::new(BAD);
    let [a, b] = &mut pair.sides;
    let sound = track(&mut a.peer, Kind::Audio, "sound");
    let picture = track(&mut a.peer, Kind::Video, "picture");
    let back = track(&mut b.peer, Kind::Video, "back");
    pair.negotiate(0);
    let added = |change: &&Change| matches!(change, Change::TrackAdded { .. });
    assert_eq!(pair.sides[1].changes.iter().filter(added).count(), 2);
    assert_eq!(pair.sides[0].changes.iter().filter(added).count(), 1);
    pair.wait_connected();

    let (sound_mid, sound_number) = number_of(&pair.sides[0].peer, sound, CodecName::Opus);
    let (mid, number) = number_of(&pair.sides[0].peer, picture, CodecName::Vp8);
    let (back_mid, back_number) = number_of(&pair.sides[1].peer, back, CodecName::Vp8);
    for n in 0..150 {
        let length = if n % 30 == 0 { 20_000 } else { 3000 };
        pair.sides[0]
            .peer
            .handle()
            .write(vp8(&mid, number, n, length));
        pair.sides[1]
            .peer
            .handle()
            .write(vp8(&back_mid, back_number, n, length));
        pair.sides[0]
            .peer
            .handle()
            .write(opus(&sound_mid, sound_number, n));
        let mut turns = 0;
        pair.wait("a moment", 5, |_| {
            turns += 1;
            turns > 3
        });
        std::thread::sleep(Duration::from_millis(10));
    }
    pair.wait("the last ones", 5, |sides| {
        let of = |side: &Side, codec| {
            side.media
                .iter()
                .filter(|encoded| encoded.codec == codec)
                .count()
        };
        of(&sides[1], CodecName::Vp8) >= 140
            && of(&sides[0], CodecName::Vp8) >= 140
            && of(&sides[1], CodecName::Opus) >= 135
    });

    let media = &pair.sides[1].media;
    let pictures: Vec<_> = media.iter().filter(|m| m.codec == CodecName::Vp8).collect();
    for picture in &pictures {
        assert_eq!(
            (&picture.mid, picture.payload, picture.rotation),
            (&mid, number, 90)
        );
        // What was lost was sent again, and each is whole.
        let n = (picture.time - pictures[0].time) / 3000 + u64::from(pictures[0].data[6]);
        let sent = vp8(&mid, number, n, picture.data.len());
        assert_eq!(
            (&picture.data, picture.key_frame),
            (&sent.data, sent.key_frame)
        );
        assert_eq!(picture.data.len(), if n % 30 == 0 { 20_000 } else { 3000 });
    }
    assert!(pictures.is_sorted_by(|one, next| one.time < next.time));
    let sound = media.iter().find(|m| m.codec == CodecName::Opus).unwrap();
    assert_eq!((sound.audio_level, sound.data.len()), (Some(-30), 80));

    let (sender, receiver) = std::sync::mpsc::channel();
    pair.sides[0]
        .peer
        .handle()
        .stats(move |stats| sender.send(stats).unwrap());
    let stats = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    let video = stats
        .outgoing
        .iter()
        .find(|stream| stream.mid == mid)
        .unwrap();
    assert_eq!((video.frames, video.key_frames), (150, 5));
    println!(
        "{} of 150 came, {} not whole",
        pictures.len(),
        pictures.iter().filter(|p| !p.contiguous).count()
    );
    assert!(video.packets > 400 && video.nacks > 0, "{video:?}");
    assert!(stats.pair.as_ref().unwrap().round_trip.is_some());
    assert_eq!(stats.pair.unwrap().local, Some(0));
    assert!(pair.sides[0].bitrate > 0);
}

#[test]
fn key_frames_are_asked_for() {
    let mut pair = Pair::new(PERFECT);
    let id = track(&mut pair.sides[0].peer, Kind::Video, "picture");
    pair.negotiate(0);
    pair.wait_connected();
    let (mid, number) = number_of(&pair.sides[0].peer, id, CodecName::Vp8);
    // Beginning in the middle, nobody can decode it.
    let mut n = 0;
    pair.wait("a request by itself", 5, |sides| {
        n += 1;
        if n % 30 != 0 {
            sides[0].peer.handle().write(vp8(&mid, number, n, 1000));
            std::thread::sleep(Duration::from_millis(5));
        }
        !sides[0].key_frames_wanted.is_empty()
    });
    let before = pair.sides[0].key_frames_wanted.len();
    std::thread::sleep(Duration::from_millis(600));
    pair.sides[1]
        .peer
        .handle()
        .request_key_frame(mid.clone(), None);
    pair.wait("a request of the page", 5, |sides| {
        sides[0].key_frames_wanted.len() > before
    });
    assert_eq!(pair.sides[0].key_frames_wanted[0], (mid, None));
}

#[test]
fn a_call_can_grow_and_change() {
    let mut pair = Pair::new(BAD);
    pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    pair.negotiate(0);
    pair.wait_connected();
    // The other side adds a picture and takes the lead.
    let picture = track(&mut pair.sides[1].peer, Kind::Video, "picture");
    assert!(pair.sides[1].peer.needs_negotiation());
    pair.negotiate(1);
    assert!(!pair.sides[1].peer.needs_negotiation());
    let (mid, number) = number_of(&pair.sides[1].peer, picture, CodecName::Vp8);
    let mut n = 0;
    let mut send = |pair: &mut Pair, from: usize, mid: &Arc<str>, number| {
        let before = pair.sides[1 - from].media.len();
        pair.wait("pictures", 10, |sides| {
            sides[from].peer.handle().write(vp8(mid, number, n, 2000));
            n += 1;
            std::thread::sleep(Duration::from_millis(5));
            sides[1 - from].media.len() > before + 20
        });
    };
    send(&mut pair, 1, &mid, number);
    // The same transceiver carries a picture back.
    let back = track(&mut pair.sides[0].peer, Kind::Video, "back");
    pair.negotiate(0);
    assert_eq!(pair.sides[0].peer.transceivers().count(), 1);
    let (back_mid, back_number) = number_of(&pair.sides[0].peer, back, CodecName::Vp8);
    assert_eq!(back_mid, mid);
    send(&mut pair, 0, &back_mid, back_number);
    send(&mut pair, 1, &mid, number);
    // One direction ends.
    pair.sides[1].peer.remove_track(picture).unwrap();
    pair.negotiate(1);
    assert!(pair.sides[1].peer.sending(picture).is_none());
    assert!(
        pair.sides[0]
            .changes
            .iter()
            .any(|change| matches!(change, Change::TrackRemoved(_)))
    );
    send(&mut pair, 0, &back_mid, back_number);
    // It ends altogether, and its place is used again.
    pair.sides[0].peer.stop(back).unwrap();
    pair.negotiate(0);
    assert_eq!(pair.sides[1].peer.transceivers().count(), 0);
    let new = track(&mut pair.sides[0].peer, Kind::Video, "new");
    pair.negotiate(0);
    let (mid, number) = number_of(&pair.sides[0].peer, new, CodecName::Vp8);
    assert_ne!(mid, back_mid);
    send(&mut pair, 0, &mid, number);
    assert_eq!(pair.sides[1].media.last().unwrap().mid, mid);
}

#[test]
fn ice_can_be_restarted() {
    let mut pair = Pair::new(BAD);
    let channel = pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    pair.negotiate(0);
    pair.wait("open", 20, |sides| {
        sides.iter().all(|side| !side.opened.is_empty())
    });
    let ufrag = |sdp: String| {
        sdp.lines()
            .find(|line| line.starts_with("a=ice-ufrag"))
            .unwrap()
            .to_owned()
    };
    for round in 0..3 {
        let from = round % 2;
        let old =
            [0, 1].map(|side| ufrag(pair.sides[side].peer.local_description(false).unwrap().sdp));
        let old_candidates = pair.sides[0].candidates.len();
        pair.sides[from].peer.restart_ice();
        assert!(pair.sides[from].peer.needs_negotiation());
        pair.negotiate(from);
        for (side, old) in old.iter().enumerate() {
            assert_ne!(
                ufrag(pair.sides[side].peer.local_description(false).unwrap().sdp),
                *old
            );
        }
        // It goes on all the time.
        let before = pair.sides[1].messages.len();
        for n in 0..20 {
            pair.sides[0]
                .peer
                .handle()
                .send(channel, true, vec![n; 100])
                .unwrap();
        }
        pair.wait("messages", 15, |sides| {
            sides[1].messages.len() == before + 20 && sides[0].candidates.len() > old_candidates
        });
        pair.wait("connected again", 15, |sides| {
            sides.iter().all(|side| {
                matches!(
                    side.ice.last(),
                    Some(IceState::Connected | IceState::Completed)
                )
            })
        });
    }
}

#[test]
fn both_can_offer_at_once() {
    let mut pair = Pair::new(BAD);
    let [a, b] = &mut pair.sides;
    let one = track(&mut a.peer, Kind::Audio, "one");
    let other = track(&mut b.peer, Kind::Audio, "other");
    let theirs = b.peer.create_offer(OfferOptions::default()).unwrap();
    b.peer.set_local(None, &theirs).unwrap();
    let ours = a.peer.create_offer(OfferOptions::default()).unwrap();
    a.peer.set_local(None, "").unwrap();
    // Side 1 is the polite one, so side 0 ignores what it says.
    b.peer.set_remote(SdpType::Offer, &ours).unwrap();
    assert_eq!(b.peer.state, SignalingState::HaveRemoteOffer);
    pair.sides[0].early.clear();
    pair.answer(1);
    pair.wait_connected();
    // Its own track fits into the section that was offered.
    assert!(pair.sides[0].peer.sending(one).is_some());
    let (mid, number) = number_of(&pair.sides[1].peer, other, CodecName::Opus);
    assert!(!pair.sides[1].peer.needs_negotiation());
    let mut n = 0;
    pair.wait("sound", 10, |sides| {
        sides[1].peer.handle().write(opus(&mid, number, n));
        n += 1;
        sides[0].media.len() > 10
    });
}

#[test]
fn channels_carry_messages_of_all_sizes() {
    let mut pair = Pair::new(BAD);
    let options = [
        ChannelOptions {
            label: "usual".into(),
            protocol: "chat".into(),
            ..Default::default()
        },
        ChannelOptions {
            ordered: false,
            ..Default::default()
        },
        ChannelOptions {
            negotiated: Some(100),
            ..Default::default()
        },
        ChannelOptions {
            ordered: false,
            reliability: Reliability::MaxRetransmits(0),
            label: "lossy".into(),
            ..Default::default()
        },
    ];
    let ids = options
        .each_ref()
        .map(|options| pair.sides[0].peer.create_channel(options.clone()).unwrap());
    let same = pair.sides[1]
        .peer
        .create_channel(options[2].clone())
        .unwrap();
    assert!(
        pair.sides[1]
            .peer
            .create_channel(options[2].clone())
            .is_err()
    );
    pair.negotiate(0);
    pair.wait("open", 20, |sides| {
        sides.iter().all(|side| side.opened.len() == 4)
    });
    assert!(pair.sides[0].opened.contains(&(ids[2], 100, None)));
    assert!(pair.sides[1].opened.contains(&(same, 100, None)));
    let told: Vec<_> = pair.sides[1]
        .opened
        .iter()
        .filter_map(|(id, _, o)| Some((*id, o.clone()?)))
        .collect();
    for index in [0, 1, 3] {
        assert!(
            told.iter().any(|(_, known)| *known == options[index]),
            "{told:?}"
        );
    }

    let sizes = [1, 2, 1000, 1200, 16_384, 65_535, 65_536, 262_144];
    for (index, size) in sizes.into_iter().enumerate() {
        for id in &ids[..3] {
            let data = (0..size).map(|at| (at / 3) as u8).collect();
            pair.sides[0]
                .peer
                .handle()
                .send(*id, index % 2 == 0, data)
                .unwrap();
        }
    }
    let total: usize = sizes.iter().sum();
    pair.wait("all of it", 40, |sides| {
        sides[1].messages.len() == 24 && sides[0].sent == 3 * total
    });
    let ours = told
        .iter()
        .find(|(_, known)| *known == options[0])
        .unwrap()
        .0;
    let ordered = pair.sides[1].messages.iter().filter(|(id, ..)| *id == ours);
    let mut count = 0;
    for ((_, binary, data), (index, size)) in ordered.zip(sizes.into_iter().enumerate()) {
        assert_eq!((data.len(), *binary), (size, index % 2 == 0));
        assert!(
            data.iter()
                .enumerate()
                .all(|(at, byte)| *byte == (at / 3) as u8)
        );
        count += 1;
    }
    assert_eq!(count, sizes.len());

    // Without sending again, some get lost and the rest arrives.
    let lossy = told
        .iter()
        .find(|(_, known)| known.label == "lossy")
        .unwrap()
        .0;
    let mut n = 0u32;
    pair.wait("some", 20, |sides| {
        sides[0]
            .peer
            .handle()
            .send(ids[3], true, n.to_be_bytes().into())
            .unwrap();
        n += 1;
        std::thread::sleep(Duration::from_millis(2));
        sides[1]
            .messages
            .iter()
            .filter(|(id, ..)| *id == lossy)
            .count()
            > 200
    });
    let unique: HashSet<_> = pair.sides[1]
        .messages
        .iter()
        .filter(|(id, ..)| *id == lossy)
        .map(|(.., data)| data)
        .collect();
    assert!(unique.len() > 200);

    // Closing waits for what is still to be sent.
    pair.sides[1].messages.clear();
    pair.sides[0]
        .peer
        .handle()
        .send(ids[0], true, vec![7; 200_000])
        .unwrap();
    pair.sides[0].peer.handle().close_channel(ids[0]);
    pair.wait("closed", 20, |sides| {
        sides[0].closed == [ids[0]] && sides[1].closed == [ours]
    });
    assert!(
        pair.sides[1]
            .messages
            .iter()
            .any(|(_, _, data)| data.len() == 200_000)
    );
    // And the number can be used again.
    pair.sides[1].peer.handle().close_channel(same);
    pair.wait("closed", 20, |sides| {
        sides[0].closed.contains(&ids[2]) && sides[1].closed.contains(&same)
    });
    for side in &mut pair.sides {
        side.opened.clear();
        side.peer.create_channel(options[2].clone()).unwrap();
    }
    pair.wait("open again", 20, |sides| {
        sides.iter().all(|side| side.opened.len() == 1)
    });
}

#[test]
fn much_goes_through() {
    let quality = Quality {
        loss: 0.001,
        delay: Duration::from_millis(1),
        jitter: Duration::from_millis(1),
    };
    let mut pair = Pair::new(quality);
    pair.sides[1].only_counts = true;
    let id = pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    pair.negotiate(0);
    pair.wait("open", 20, |sides| !sides[0].opened.is_empty());
    const ALL: usize = 50 << 20;
    let start = std::time::Instant::now();
    let mut given = 0;
    pair.wait("50 MB", 55, |sides| {
        while given < ALL && given - sides[0].sent < 4 << 20 {
            sides[0]
                .peer
                .handle()
                .send(id, true, vec![1; 65_536])
                .unwrap();
            given += 65_536;
        }
        sides[1].received == ALL
    });
    println!("{:.1} MB/s", 50.0 / start.elapsed().as_secs_f64());
}

#[test]
fn silence_is_noticed_and_closing_is_clean() {
    let network = FakeNetwork::new(PERFECT);
    let calls = [network.calls("10.0.0.1"), network.calls("10.0.0.2")];
    let mut pair = Pair::with(calls, &config());
    let id = pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    pair.negotiate(0);
    pair.wait("open", 20, |sides| {
        sides.iter().all(|side| !side.opened.is_empty())
    });
    network.set_quality(Quality {
        loss: 1.0,
        ..PERFECT
    });
    pair.wait("noticed", 12, |sides| {
        sides
            .iter()
            .all(|side| side.connection == ConnectionState::Disconnected)
    });
    network.set_quality(PERFECT);
    pair.wait_connected();
    pair.sides[0]
        .peer
        .handle()
        .send(id, false, b"still here".to_vec())
        .unwrap();
    pair.wait("message", 10, |sides| sides[1].messages.len() == 1);
    pair.sides[0].peer.close();
    pair.wait("closed", 10, |sides| {
        sides[0].is_closed && sides[1].closed.len() == 1
    });
    assert!(
        pair.sides[0]
            .peer
            .create_offer(OfferOptions::default())
            .is_err()
    );
}

#[test]
fn several_sizes_are_sent_at_once() {
    let mut pair = Pair::new(PERFECT);
    let encodings = ["q", "h", "f"].map(|rid| Encoding {
        rid: Some(rid.into()),
        ..Default::default()
    });
    let id = pair.sides[0]
        .peer
        .add_transceiver(
            Kind::Video,
            Direction::SendOnly,
            Some("picture"),
            &[],
            &encodings,
        )
        .unwrap();
    let offer = pair.sides[0]
        .peer
        .create_offer(OfferOptions::default())
        .unwrap();
    assert!(offer.contains("a=rid:h send\r\n") && offer.contains("a=simulcast:send q;h;f\r\n"));
    pair.sides[0].peer.set_local(None, &offer).unwrap();
    // We do not offer to receive several, so a media server is played here.
    pair.sides[1]
        .peer
        .set_remote(SdpType::Offer, &offer)
        .unwrap();
    let answer = pair.sides[1].peer.create_answer().unwrap();
    pair.sides[1].peer.set_local(None, &answer).unwrap();
    let answer = answer + "a=rid:q recv\r\na=rid:f recv\r\na=simulcast:recv q;f\r\n";
    pair.sides[0]
        .peer
        .set_remote(SdpType::Answer, &answer)
        .unwrap();
    let sending = pair.sides[0].peer.sending(id).unwrap();
    assert_eq!(
        sending.rids.iter().map(|rid| &**rid).collect::<Vec<_>>(),
        ["q", "f"]
    );
    for side in &mut pair.sides {
        side.take_early();
    }
    pair.wait_connected();
    for n in 0..30 {
        for rid in &sending.rids {
            let encoded = vp8(&sending.mid, sending.codecs[0].payload, n, 1000);
            pair.sides[0].peer.handle().write(Encoded {
                rid: Some(rid.clone()),
                ..encoded
            });
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_secs(1));
    let (sender, receiver) = std::sync::mpsc::channel();
    pair.sides[0]
        .peer
        .handle()
        .stats(move |stats| sender.send(stats).unwrap());
    let stats = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(stats.outgoing.len(), 2, "{:?}", stats.outgoing);
    let sources: HashSet<_> = stats
        .outgoing
        .iter()
        .map(|stream| stream.ssrc.unwrap())
        .collect();
    // Google Meet looks for them in the offer.
    let offered = |ssrc: &u32| offer.contains(&format!("a=ssrc:{ssrc} cname:"));
    assert_eq!(offer.matches("a=ssrc-group:FID ").count(), 3, "{offer}");
    assert!(sources.iter().all(offered), "{sources:?} {offer}");
    assert_eq!(sources.len(), 2);
    assert!(
        stats.outgoing.iter().all(|stream| stream.packets >= 25),
        "{:?}",
        stats.outgoing
    );
}

#[test]
fn tones_can_be_sent() {
    let mut pair = Pair::new(PERFECT);
    let id = track(&mut pair.sides[0].peer, Kind::Audio, "sound");
    pair.negotiate(0);
    pair.wait_connected();
    let (mid, number) = number_of(&pair.sides[0].peer, id, CodecName::Opus);
    for n in 0..5 {
        pair.sides[0].peer.handle().write(opus(&mid, number, n));
    }
    pair.sides[0]
        .peer
        .handle()
        .send_tone(mid.clone(), 5, Duration::from_millis(100));
    pair.wait("the tone", 5, |sides| {
        sides[0].tones == 1
            && sides[1]
                .media
                .iter()
                .any(|m| m.codec == CodecName::TelephoneEvent && m.data[0] == 5)
    });
}

#[test]
fn somebody_in_between_is_noticed() {
    let mut pair = Pair::new(PERFECT);
    pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    let offer = pair.sides[0]
        .peer
        .create_offer(OfferOptions::default())
        .unwrap();
    let ours = pair.sides[0]
        .peer
        .certificate()
        .fingerprint()
        .to_uppercase();
    let other = Certificate::generate(None)
        .unwrap()
        .fingerprint()
        .to_uppercase();
    pair.sides[0].peer.set_local(None, &offer).unwrap();
    pair.sides[1]
        .peer
        .set_remote(SdpType::Offer, &offer.replace(&ours, &other))
        .unwrap();
    pair.answer(1);
    pair.wait("failed", 20, |sides| {
        sides[1].connection == ConnectionState::Failed
    });
    assert!(pair.sides.iter().all(|side| side.opened.is_empty()));
}

#[test]
fn empty_messages_arrive() {
    let mut pair = Pair::new(BAD);
    let id = pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    pair.negotiate(0);
    pair.wait("open", 20, |sides| !sides[0].opened.is_empty());
    let all = [(false, ""), (true, "one"), (true, ""), (false, "two")];
    for (binary, text) in all {
        let data = text.as_bytes().to_vec();
        pair.sides[0].peer.handle().send(id, binary, data).unwrap();
    }
    pair.wait("all of them", 20, |sides| sides[1].messages.len() == all.len());
    for ((_, binary, data), sent) in pair.sides[1].messages.iter().zip(all) {
        assert_eq!((*binary, data.as_slice()), (sent.0, sent.1.as_bytes()));
    }
    pair.wait("nothing waiting", 5, |sides| sides[0].sent == 6);
}
