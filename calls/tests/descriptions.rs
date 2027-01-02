//! What descriptions say and how they change a connection, as the specification has it.

mod common;

use common::{FakeNetwork, PERFECT, Pair, config};
use sanderling_calls::*;

fn peers() -> [Peer; 2] {
    let network = FakeNetwork::new(PERFECT);
    ["10.0.0.1", "10.0.0.2"].map(|ip| {
        let mut calls = network.calls(ip);
        let peer = calls.peer(&config(), |_| {}).unwrap();
        // The peers live on without it, but do nothing in the network.
        peer
    })
}

fn offer(peer: &mut Peer) -> String {
    peer.set_local(Some(SdpType::Offer), "").unwrap();
    peer.local_description(true).unwrap().sdp
}

fn answer(peer: &mut Peer, offer: &str) -> (Vec<Change>, String) {
    let changes = peer.set_remote(SdpType::Offer, offer).unwrap();
    peer.set_local(None, "").unwrap();
    (changes, peer.local_description(false).unwrap().sdp)
}

fn kind(result: Result<impl std::fmt::Debug, Error>) -> ErrorKind {
    result.unwrap_err().kind
}

fn lines<'a>(sdp: &'a str, start: &str) -> Vec<&'a str> {
    sdp.lines().filter(|line| line.starts_with(start)).collect()
}

fn directions(peer: &Peer) -> Vec<(Direction, Option<Direction>)> {
    peer.transceivers()
        .map(|t| (t.direction, t.current_direction))
        .collect()
}

#[test]
fn an_offer_says_what_it_has_to() {
    let [mut a, _] = peers();
    a.add_track(Kind::Audio, "sound", &["one".into(), "two".into()])
        .unwrap();
    a.add_transceiver(Kind::Video, Direction::RecvOnly, None, &[], &[])
        .unwrap();
    a.create_channel(ChannelOptions::default()).unwrap();
    assert!(a.needs_negotiation());
    let sdp = a.create_offer(OfferOptions::default()).unwrap();
    // Nothing is in effect yet.
    assert!(
        a.transceivers()
            .all(|transceiver| transceiver.mid.is_none())
    );
    assert_eq!(a.state, SignalingState::Stable);
    assert_eq!(lines(&sdp, "a=group:"), ["a=group:BUNDLE 0 1 2"]);
    assert_eq!(lines(&sdp, "a=mid:"), ["a=mid:0", "a=mid:1", "a=mid:2"]);
    assert_eq!(
        lines(&sdp, "a=msid:"),
        ["a=msid:one sound", "a=msid:two sound"]
    );
    assert_eq!(lines(&sdp, "a=setup:"), ["a=setup:actpass"; 3]);
    assert_eq!(lines(&sdp, "a=rtcp-mux").len(), 2);
    let print = format!(
        "a=fingerprint:sha-256 {}",
        a.certificate().fingerprint().to_uppercase()
    );
    assert_eq!(lines(&sdp, "a=fingerprint:"), [&*print; 3]);
    assert!(sdp.contains("m=audio 9 UDP/TLS/RTP/SAVPF 111 110\r\n"));
    assert!(sdp.contains("a=rtpmap:111 opus/48000/2\r\n"));
    // It can decode VP9 and AV1, so it offers them where it only receives.
    let video = &sdp[sdp.find("m=video").unwrap()..];
    assert!(video.contains(" VP9/90000") && video.contains(" AV1/90000"));
    assert!(video.contains("a=recvonly\r\n") && !video.contains("a=ssrc:"));
    assert!(sdp.contains("m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n"));
    assert_eq!(lines(&sdp, "o=").len(), 1);

    a.set_local(None, "").unwrap();
    let mids: Vec<_> = a.transceivers().map(|t| t.mid.clone().unwrap()).collect();
    assert_eq!((&*mids[0], &*mids[1]), ("0", "1"));
    assert_eq!(a.state, SignalingState::HaveLocalOffer);
}

#[test]
fn directions_follow_both_sides() {
    let [mut a, mut b] = peers();
    let one = a.add_track(Kind::Audio, "sound", &["s".into()]).unwrap();
    let sdp = offer(&mut a);
    let (changes, reply) = answer(&mut b, &sdp);
    let id = b.transceivers().next().unwrap().id;
    let state = |state| Change::SignalingState(state);
    assert_eq!(
        changes,
        [
            Change::TransceiverAdded(id),
            state(SignalingState::HaveRemoteOffer),
            Change::TrackAdded {
                transceiver: id,
                streams: vec!["s".into()]
            },
        ]
    );
    assert_eq!(
        a.set_remote(SdpType::Answer, &reply).unwrap(),
        [state(SignalingState::Stable)]
    );
    assert_eq!(
        directions(&a),
        [(Direction::SendRecv, Some(Direction::SendOnly))]
    );
    assert_eq!(
        directions(&b),
        [(Direction::RecvOnly, Some(Direction::RecvOnly))]
    );
    assert!(!a.needs_negotiation() && !b.needs_negotiation());
    assert!(a.sending(one).is_some() && b.sending(id).is_none());

    // The other side takes it for its own track, which only then needs an exchange.
    assert_eq!(b.add_track(Kind::Audio, "back", &[]).unwrap(), id);
    assert_eq!(directions(&b)[0].0, Direction::SendRecv);
    assert!(b.needs_negotiation());
    let sdp = offer(&mut b);
    let (changes, reply) = answer(&mut a, &sdp);
    assert!(changes.contains(&Change::TrackAdded {
        transceiver: one,
        streams: vec![]
    }));
    b.set_remote(SdpType::Answer, &reply).unwrap();
    assert_eq!(
        directions(&a),
        [(Direction::SendRecv, Some(Direction::SendRecv))]
    );

    // Another track in its place changes nothing, but its absence does.
    a.replace_track(one, Some("other")).unwrap();
    assert!(!a.needs_negotiation());
    assert_eq!(
        kind(a.add_track(Kind::Audio, "other", &[])),
        ErrorKind::InvalidAccess
    );
    a.remove_track(one).unwrap();
    assert!(a.needs_negotiation());
    let sdp = offer(&mut a);
    let (changes, reply) = answer(&mut b, &sdp);
    assert!(changes.contains(&Change::TrackRemoved(id)));
    a.set_remote(SdpType::Answer, &reply).unwrap();
    assert_eq!(
        directions(&a),
        [(Direction::RecvOnly, Some(Direction::RecvOnly))]
    );
}

#[test]
fn a_rollback_leaves_nothing_behind() {
    let [mut a, mut b] = peers();
    let one = a.add_track(Kind::Audio, "sound", &[]).unwrap();
    let sdp = offer(&mut a);
    let changes = a.set_local(Some(SdpType::Rollback), "").unwrap();
    assert_eq!(changes, [Change::SignalingState(SignalingState::Stable)]);
    assert_eq!(a.transceiver(one).unwrap().mid, None);
    assert!(a.local_description(true).is_none() && a.needs_negotiation());
    assert_eq!(
        kind(a.set_local(Some(SdpType::Rollback), "")),
        ErrorKind::InvalidState
    );

    b.set_remote(SdpType::Offer, &sdp).unwrap();
    let id = b.transceivers().next().unwrap().id;
    let changes = b.set_remote(SdpType::Rollback, "").unwrap();
    assert!(changes.contains(&Change::TrackRemoved(id)));
    assert!(changes.contains(&Change::TransceiverRemoved(id)));
    assert_eq!(b.transceivers().count(), 0);
    // But one that got a track in the meantime stays.
    b.set_remote(SdpType::Offer, &sdp).unwrap();
    let id = b.add_track(Kind::Audio, "mine", &[]).unwrap();
    b.set_remote(SdpType::Rollback, "").unwrap();
    assert_eq!(
        b.transceivers()
            .map(|t| (t.id, t.mid.clone()))
            .collect::<Vec<_>>(),
        [(id, None)]
    );
}

#[test]
fn pranswers_come_before_answers() {
    let [mut a, mut b] = peers();
    a.add_track(Kind::Audio, "sound", &[]).unwrap();
    let sdp = offer(&mut a);
    b.set_remote(SdpType::Offer, &sdp).unwrap();
    let early = b.create_answer().unwrap();
    b.set_local(Some(SdpType::Pranswer), &early).unwrap();
    assert_eq!(b.state, SignalingState::HaveLocalPranswer);
    a.set_remote(SdpType::Pranswer, &early).unwrap();
    assert_eq!(a.state, SignalingState::HaveRemotePranswer);
    assert_eq!(a.remote_description(true).unwrap().kind, SdpType::Pranswer);
    assert_eq!(directions(&a)[0].1, None);
    assert_eq!(
        kind(a.set_remote(SdpType::Offer, &sdp)),
        ErrorKind::InvalidState
    );
    let last = b.create_answer().unwrap();
    b.set_local(Some(SdpType::Answer), &last).unwrap();
    a.set_remote(SdpType::Answer, &last).unwrap();
    assert_eq!(
        (a.state, b.state),
        (SignalingState::Stable, SignalingState::Stable)
    );
    assert!(a.remote_description(true).is_none());
}

#[test]
fn preferences_choose_the_codec() {
    let [mut a, mut b] = peers();
    let id = a.add_track(Kind::Video, "picture", &[]).unwrap();
    let all = usual_codecs(true, true, true);
    let h264 = all
        .iter()
        .find(|codec| codec.name == CodecName::H264)
        .unwrap()
        .clone();
    let vp8 = all
        .iter()
        .find(|codec| codec.name == CodecName::Vp8)
        .unwrap()
        .clone();
    let mut unknown = vp8.clone();
    unknown.clock_rate = 1;
    assert_eq!(
        kind(a.set_codec_preferences(id, &[unknown])),
        ErrorKind::InvalidModification
    );
    a.set_codec_preferences(id, &[h264, vp8]).unwrap();
    let sdp = offer(&mut a);
    assert!(
        sdp.contains("m=video 9 UDP/TLS/RTP/SAVPF 102 103 96 97\r\n"),
        "{sdp}"
    );
    assert!(!sdp.contains("VP9"));
    let (_, reply) = answer(&mut b, &sdp);
    a.set_remote(SdpType::Answer, &reply).unwrap();
    let sending = a.sending(id).unwrap();
    assert_eq!(sending.codecs[0].codec.name, CodecName::H264);
    assert_eq!(sending.codecs[0].payload, 102);
    // What nobody can encode is never there to be sent.
    assert!(sending.codecs.iter().all(|codec| codec.codec.encodes));
}

#[test]
fn wrong_calls_are_refused() {
    let [mut a, mut b] = peers();
    assert_eq!(kind(a.create_answer()), ErrorKind::InvalidState);
    assert_eq!(
        kind(a.set_remote(SdpType::Answer, "")),
        ErrorKind::InvalidState
    );
    assert_eq!(kind(a.add_candidate(None)), ErrorKind::InvalidState);
    a.add_track(Kind::Audio, "sound", &[]).unwrap();
    let sdp = a.create_offer(OfferOptions::default()).unwrap();
    assert!(matches!(
        kind(b.set_remote(SdpType::Offer, "v=0\r\nnonsense")),
        ErrorKind::SdpSyntax { .. }
    ));
    let without = |start: &str| -> String {
        sdp.lines()
            .filter(|line| !line.starts_with(start))
            .map(|line| format!("{line}\r\n"))
            .collect()
    };
    for missing in ["a=ice-ufrag", "a=fingerprint", "a=rtcp-mux"] {
        assert_eq!(
            kind(b.set_remote(SdpType::Offer, &without(missing))),
            ErrorKind::InvalidAccess
        );
        assert_eq!(b.state, SignalingState::Stable);
        assert_eq!(b.transceivers().count(), 0);
    }
    // Codecs may be taken out of our own offer, but not whole sections.
    let changed = without("a=rtcp-fb");
    a.set_local(Some(SdpType::Offer), &changed).unwrap();
    let cut = &sdp[..sdp.find("m=audio").unwrap()];
    assert_eq!(
        kind(a.set_local(Some(SdpType::Offer), cut)),
        ErrorKind::InvalidModification
    );

    let (_, reply) = answer(&mut b, &changed);
    let none = &reply[..reply.find("m=audio").unwrap()];
    assert_eq!(
        kind(a.set_remote(SdpType::Answer, none)),
        ErrorKind::InvalidAccess
    );
    a.set_remote(SdpType::Answer, &reply).unwrap();
    let mut candidate = IceCandidate {
        candidate: "candidate:1 1 udp 1 10.0.0.9 9 typ host".into(),
        mid: Some("7".into()),
        line: None,
        username_fragment: None,
    };
    assert_eq!(
        kind(a.add_candidate(Some(&candidate))),
        ErrorKind::Operation
    );
    candidate.mid = Some("0".into());
    a.add_candidate(Some(&candidate)).unwrap();
    let described = a.remote_description(false).unwrap().sdp;
    assert!(described.contains("a=candidate:1 1 udp 1 10.0.0.9 9 typ host\r\n"));
    candidate.candidate = "candidate:nonsense".into();
    assert_eq!(
        kind(a.add_candidate(Some(&candidate))),
        ErrorKind::Operation
    );

    a.close();
    assert_eq!(
        kind(a.create_offer(OfferOptions::default())),
        ErrorKind::InvalidState
    );
    assert_eq!(
        kind(a.add_track(Kind::Audio, "x", &[])),
        ErrorKind::InvalidState
    );
    assert_eq!(
        kind(a.create_channel(ChannelOptions::default())),
        ErrorKind::InvalidState
    );
}

#[test]
fn old_options_make_receivers() {
    let [mut a, _] = peers();
    let options = OfferOptions {
        receive_video: Some(true),
        ..Default::default()
    };
    a.create_offer(options).unwrap();
    a.create_offer(options).unwrap();
    assert_eq!(directions(&a), [(Direction::RecvOnly, None)]);
}

#[test]
fn a_restart_changes_the_names() {
    let mut pair = Pair::new(PERFECT);
    pair.sides[0]
        .peer
        .create_channel(ChannelOptions::default())
        .unwrap();
    pair.negotiate(0);
    pair.wait_connected();
    let ufrag = |peer: &Peer| {
        let sdp = peer.local_description(false).unwrap().sdp;
        lines(&sdp, "a=ice-ufrag")[0].to_owned()
    };
    let before = [ufrag(&pair.sides[0].peer), ufrag(&pair.sides[1].peer)];
    let same = pair.sides[0]
        .peer
        .create_offer(OfferOptions::default())
        .unwrap();
    assert!(same.contains(&before[0]));
    let restart = OfferOptions {
        ice_restart: true,
        ..Default::default()
    };
    let sdp = pair.sides[0].peer.create_offer(restart).unwrap();
    assert!(!sdp.contains(&before[0]));
    pair.offer(0, &sdp);
    assert_ne!(ufrag(&pair.sides[0].peer), before[0]);
    assert_ne!(ufrag(&pair.sides[1].peer), before[1]);
}

#[test]
fn certificates_can_be_kept() {
    let network = FakeNetwork::new(PERFECT);
    let certificate = Certificate::generate(None).unwrap();
    let with = |certificate| Config {
        certificate: Some(certificate),
        ..config()
    };
    let mut calls = network.calls("10.0.0.1");
    let mut peer = calls.peer(&with(certificate.clone()), |_| {}).unwrap();
    peer.create_channel(ChannelOptions::default()).unwrap();
    assert!(offer(&mut peer).contains(&certificate.fingerprint().to_uppercase()));
    let old = Certificate::generate(Some(std::time::Duration::ZERO)).unwrap();
    assert_eq!(
        calls.peer(&with(old), |_| {}).err().unwrap().kind,
        ErrorKind::InvalidAccess
    );
}
