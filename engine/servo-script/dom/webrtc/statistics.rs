/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! What `getStats()` shows, as <https://w3c.github.io/webrtc-stats/> names it.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sanderling_calls::{Codec, Kind, PayloadCodec, Stats, StreamStats};
use sanderling_media::call::{Received, Sent, Source, call_codecs};
use serde_json::{Map, Value, json};

/// The page may ask only for what one of its tracks has to do with.
pub(crate) enum Wanted {
    All,
    /// By their `mid`s.
    Sender(Option<String>),
    Receiver(Option<String>),
}

pub(crate) struct SenderFacts {
    pub(crate) id: u32,
    pub(crate) mid: Option<String>,
    pub(crate) kind: Kind,
    pub(crate) track: Option<String>,
    pub(crate) source: Source,
    pub(crate) sent: Vec<Sent>,
    pub(crate) codecs: Vec<PayloadCodec>,
}

pub(crate) struct ReceiverFacts {
    pub(crate) mid: Option<String>,
    pub(crate) kind: Kind,
    pub(crate) track: String,
    pub(crate) received: Received,
    pub(crate) codecs: Vec<PayloadCodec>,
}

pub(crate) struct ChannelFacts {
    pub(crate) channel: u32,
    pub(crate) label: String,
    pub(crate) protocol: String,
    pub(crate) state: &'static str,
}

pub(crate) struct Facts {
    /// Milliseconds since 1970.
    pub(crate) now: f64,
    pub(crate) wanted: Wanted,
    pub(crate) stats: Stats,
    pub(crate) dtls_state: &'static str,
    pub(crate) ice_state: &'static str,
    pub(crate) ice_role: &'static str,
    pub(crate) username_fragment: Option<String>,
    pub(crate) fingerprint: String,
    pub(crate) certificate: Vec<u8>,
    pub(crate) senders: Vec<SenderFacts>,
    pub(crate) receivers: Vec<ReceiverFacts>,
    pub(crate) channels: Vec<ChannelFacts>,
}

struct Report {
    now: f64,
    objects: Vec<Value>,
}

impl Report {
    /// Members that are null are not there at all.
    fn add(&mut self, id: &str, kind: &str, members: Value) {
        if self.objects.iter().any(|object| object["id"] == id) {
            return;
        }
        let mut object = Map::new();
        object.insert("id".to_owned(), id.into());
        object.insert("timestamp".to_owned(), self.now.into());
        object.insert("type".to_owned(), kind.into());
        if let Value::Object(members) = members {
            object.extend(members.into_iter().filter(|(_, value)| !value.is_null()));
        }
        self.objects.push(Value::Object(object));
    }

    /// Returns its name.
    fn add_codec(&mut self, mid: &str, payload: u8, codec: &Codec) -> String {
        let id = format!("C{mid}_{payload}");
        self.add(&id, "codec", json!({
            "payloadType": payload,
            "transportId": TRANSPORT,
            "mimeType": codec.mime_type(),
            "clockRate": codec.clock_rate,
            "channels": codec.channels,
            "sdpFmtpLine": (!codec.parameters.is_empty()).then_some(&codec.parameters),
        }));
        id
    }
}

const TRANSPORT: &str = "T01";

/// Whether the codec of the media crate is this one, which `sanderling-calls` has.
fn is_codec(codec: &Codec, name: &str) -> bool {
    codec.name.as_str().eq_ignore_ascii_case(name)
}

fn find<'a>(
    codecs: &'a [PayloadCodec],
    payload: Option<u8>,
    name: Option<&str>,
) -> Option<(u8, &'a Codec)> {
    let by_payload = codecs.iter().find(|known| Some(known.payload) == payload);
    let by_name = || codecs.iter().find(|known| name.is_some_and(|name| is_codec(&known.codec, name)));
    by_payload.or_else(by_name).map(|known| (known.payload, &known.codec))
}

pub(crate) fn report(facts: &Facts) -> Vec<Value> {
    let stats = &facts.stats;
    let mut report = Report { now: facts.now, objects: Vec::new() };
    let of = |mid: &Option<String>| {
        let mid = mid.clone();
        move |stream: &&StreamStats| mid.as_deref() == Some(&*stream.mid)
    };

    for sender in &facts.senders {
        match &facts.wanted {
            Wanted::Receiver(_) => continue,
            Wanted::Sender(mid) if *mid != sender.mid => continue,
            _ => {},
        }
        let is_video = sender.kind == Kind::Video;
        let source_id = sender.track.as_ref().map(|_| format!("S{}", sender.id));
        if let (Some(id), Some(track)) = (&source_id, &sender.track) {
            let source = &sender.source;
            let members = if is_video {
                json!({
                    "width": source.size.map(|size| size.0),
                    "height": source.size.map(|size| size.1),
                    "frames": source.frames,
                    "framesPerSecond": source.frames_per_second,
                })
            } else {
                json!({
                    "audioLevel": source.audio_level,
                    "totalAudioEnergy": source.audio_energy,
                    "totalSamplesDuration": source.audio_duration,
                })
            };
            let mut members = members;
            members["trackIdentifier"] = track.as_str().into();
            members["kind"] = sender.kind.as_str().into();
            report.add(id, "media-source", members);
        }
        let Some(mid) = &sender.mid else { continue };
        for stream in stats.outgoing.iter().filter(of(&sender.mid)) {
            let Some(ssrc) = stream.ssrc else { continue };
            let sent = sender.sent.iter().find(|sent| sent.rid == stream.rid);
            let sent = sent.cloned().unwrap_or_default();
            let name = sent.codec.map(|codec| format!("{codec:?}"));
            let codec = find(&sender.codecs, stream.payload, name.as_deref())
                .map(|(payload, codec)| (report.add_codec(mid, payload, codec), codec));
            let id = format!("O{ssrc}");
            let remote_id = format!("RI{ssrc}");
            let has_heard = stream.loss.is_some() || stream.round_trip.is_some();
            let mut members = json!({
                "ssrc": ssrc,
                "kind": sender.kind.as_str(),
                "mediaType": sender.kind.as_str(),
                "transportId": TRANSPORT,
                "codecId": codec.as_ref().map(|(id, _)| id),
                "mid": mid,
                "rid": stream.rid.as_deref(),
                "mediaSourceId": source_id,
                "remoteId": has_heard.then_some(&remote_id),
                "packetsSent": stream.packets,
                "bytesSent": stream.bytes,
                "headerBytesSent": stream.packets * 12,
                "nackCount": stream.nacks,
                "active": sent.active,
                "targetBitrate": sent.target_bitrate,
                "retransmittedPacketsSent": 0,
                "retransmittedBytesSent": 0,
            });
            if is_video {
                members.as_object_mut().expect("just made").extend(
                    json!({
                        "frameWidth": sent.size.map(|size| size.0),
                        "frameHeight": sent.size.map(|size| size.1),
                        "framesPerSecond": sent.frames_per_second,
                        "framesSent": stream.frames,
                        "framesEncoded": sent.frames,
                        "keyFramesEncoded": sent.key_frames,
                        "hugeFramesSent": 0,
                        "totalEncodeTime": sent.encode_time.as_secs_f64(),
                        "totalEncodedBytesTarget": sent.bytes,
                        "pliCount": stream.plis,
                        "firCount": stream.firs,
                        "qualityLimitationReason": match sent.limited_by {
                            "" => "none",
                            reason => reason,
                        },
                        "qualityLimitationResolutionChanges": sent.size_changes,
                        "encoderImplementation": "Sanderling",
                    })
                    .as_object_mut()
                    .expect("just made")
                    .clone(),
                );
            }
            report.add(&id, "outbound-rtp", members);
            if has_heard {
                let rate = codec.as_ref().map_or(90_000, |(_, codec)| codec.clock_rate);
                report.add(&remote_id, "remote-inbound-rtp", json!({
                    "ssrc": ssrc,
                    "kind": sender.kind.as_str(),
                    "transportId": TRANSPORT,
                    "codecId": codec.as_ref().map(|(id, _)| id),
                    "localId": id,
                    "fractionLost": stream.loss,
                    "packetsLost": stream.packets_lost,
                    "jitter": stream.jitter.map(|jitter| f64::from(jitter) / f64::from(rate)),
                    "roundTripTime": stream.round_trip.map(|time| time.as_secs_f64()),
                }));
            }
        }
    }

    for receiver in &facts.receivers {
        match &facts.wanted {
            Wanted::Sender(_) => continue,
            Wanted::Receiver(mid) if *mid != receiver.mid => continue,
            _ => {},
        }
        let Some(mid) = &receiver.mid else { continue };
        for stream in stats.incoming.iter().filter(of(&receiver.mid)) {
            let Some(ssrc) = stream.ssrc else { continue };
            let received = &receiver.received;
            let name = received.codec.map(|codec| format!("{codec:?}"));
            let codec = find(&receiver.codecs, stream.payload, name.as_deref())
                .or_else(|| {
                    let known = call_codecs().iter();
                    let mut known = known.filter(|known| {
                        name.as_deref().is_some_and(|name| is_codec(known, name))
                    });
                    Some((stream.payload?, known.next()?))
                })
                .map(|(payload, codec)| (report.add_codec(mid, payload, codec), codec));
            let rate = codec.as_ref().map_or(90_000, |(_, codec)| codec.clock_rate);
            let is_new = stream.packets == 0;
            let mut members = json!({
                "ssrc": ssrc,
                "kind": receiver.kind.as_str(),
                "mediaType": receiver.kind.as_str(),
                "transportId": TRANSPORT,
                "codecId": codec.as_ref().map(|(id, _)| id),
                "mid": mid,
                "trackIdentifier": receiver.track,
                "packetsReceived": stream.packets,
                "packetsLost": stream.packets_lost.unwrap_or(0),
                "bytesReceived": stream.bytes,
                "headerBytesReceived": stream.packets * 12,
                "jitter": f64::from(stream.jitter.unwrap_or(0)) / f64::from(rate),
                "nackCount": stream.nacks,
                "lastPacketReceivedTimestamp": received.last.map(|(at, ..)| {
                    facts.now - at.elapsed().as_secs_f64() * 1000.0
                }),
            });
            let more = if receiver.kind == Kind::Video {
                json!({
                    "framesReceived": received.frames,
                    "framesDecoded": received.decoded,
                    "keyFramesDecoded": received.key_frames,
                    "framesDropped": received.dropped,
                    "frameWidth": received.size.map(|size| size.0),
                    "frameHeight": received.size.map(|size| size.1),
                    "framesPerSecond": received.frames_per_second,
                    "totalDecodeTime": received.decode_time.as_secs_f64(),
                    "freezeCount": received.freezes,
                    "totalFreezesDuration": received.freeze_time.as_secs_f64(),
                    "pliCount": received.key_frames_wanted.max(stream.plis),
                    "firCount": stream.firs,
                    "decoderImplementation": "Sanderling",
                })
            } else {
                // Samples, of which there are 48000 in a second.
                let sound = &received.sound;
                json!({
                    "totalSamplesReceived": sound.given,
                    "concealedSamples": sound.concealed,
                    "silentConcealedSamples": sound.silent,
                    "concealmentEvents": sound.concealments,
                    "insertedSamplesForDeceleration": sound.inserted,
                    "removedSamplesForAcceleration": sound.removed,
                    "packetsDiscarded": sound.discarded,
                    "jitterBufferDelay": sound.delay,
                    "jitterBufferTargetDelay": sound.target_delay,
                    "jitterBufferEmittedCount": sound.given,
                    "audioLevel": received.audio_level,
                    "totalAudioEnergy": received.audio_energy,
                    "totalSamplesDuration": received.audio_duration,
                })
            };
            if let (Some(members), Value::Object(more)) = (members.as_object_mut(), more) {
                members.extend(more);
            }
            if !is_new {
                report.add(&format!("I{ssrc}"), "inbound-rtp", members);
            }
        }
    }

    if matches!(facts.wanted, Wanted::All) {
        report.add("P", "peer-connection", json!({
            "dataChannelsOpened": stats.channels_opened,
            "dataChannelsClosed": stats.channels_closed,
        }));
        for channel in &stats.channels {
            let known = facts.channels.iter().find(|known| known.channel == channel.channel.0);
            report.add(&format!("D{}", channel.channel.0), "data-channel", json!({
                "label": known.map_or("", |known| &known.label),
                "protocol": known.map_or("", |known| &known.protocol),
                "dataChannelIdentifier": channel.id,
                "state": known.map_or("closed", |known| known.state),
                "messagesSent": channel.messages_sent,
                "messagesReceived": channel.messages_received,
                "bytesSent": channel.bytes_sent,
                "bytesReceived": channel.bytes_received,
            }));
        }
    }

    add_transport(&mut report, facts);
    report.objects
}

fn add_transport(report: &mut Report, facts: &Facts) {
    let stats = &facts.stats;
    // As long as nothing was agreed there is no transport.
    if facts.ice_role == "unknown" {
        return;
    }
    let (algorithm, value) = facts.fingerprint.split_once(' ').unwrap_or(("", ""));
    report.add("CF1", "certificate", json!({
        "fingerprint": value,
        "fingerprintAlgorithm": algorithm,
        "base64Certificate": STANDARD.encode(&facts.certificate),
    }));
    let remote = stats.remote_fingerprint.as_deref().and_then(|print| print.split_once(' '));
    if let Some((algorithm, value)) = remote {
        report.add("CF2", "certificate", json!({
            "fingerprint": value,
            "fingerprintAlgorithm": algorithm,
            // It is not kept.
            "base64Certificate": "",
        }));
    }
    let candidates = [
        (&stats.local_candidates, "local-candidate", "L"),
        (&stats.remote_candidates, "remote-candidate", "R"),
    ];
    for (candidates, kind, letter) in candidates {
        for (index, candidate) in candidates.iter().enumerate() {
            // As in Chrome, not even the name that hides it.
            let address = candidate.address.as_deref().filter(|name| !name.ends_with(".local"));
            report.add(&format!("{letter}{index}"), kind, json!({
                "transportId": TRANSPORT,
                "address": address,
                "ip": address,
                "port": candidate.port,
                "protocol": "udp",
                "candidateType": candidate.kind,
                "priority": candidate.priority,
                "url": candidate.url,
                "relayProtocol": candidate.relay_protocol,
                "usernameFragment": match kind {
                    "local-candidate" => facts.username_fragment.as_deref(),
                    _ => None,
                },
            }));
        }
    }
    let pair = stats.pair.as_ref().and_then(|pair| {
        let (local, remote) = (pair.local?, pair.remote?);
        let id = format!("CP{local}_{remote}");
        report.add(&id, "candidate-pair", json!({
            "transportId": TRANSPORT,
            "localCandidateId": format!("L{local}"),
            "remoteCandidateId": format!("R{remote}"),
            "state": "succeeded",
            "nominated": true,
            "selected": true,
            "writable": true,
            "bytesSent": stats.bytes_sent,
            "bytesReceived": stats.bytes_received,
            "packetsSent": stats.packets_sent,
            "packetsReceived": stats.packets_received,
            "currentRoundTripTime": pair.round_trip.map(|time| time.as_secs_f64()),
            "totalRoundTripTime": pair.total_round_trip.as_secs_f64(),
            "responsesReceived": pair.responses_received,
            "availableOutgoingBitrate": stats.available_outgoing_bitrate,
        }));
        Some(id)
    });
    report.add(TRANSPORT, "transport", json!({
        "bytesSent": stats.bytes_sent,
        "bytesReceived": stats.bytes_received,
        "packetsSent": stats.packets_sent,
        "packetsReceived": stats.packets_received,
        "dtlsState": facts.dtls_state,
        "iceState": facts.ice_state,
        "iceRole": facts.ice_role,
        "dtlsRole": match stats.dtls_client {
            Some(true) => "client",
            Some(false) => "server",
            None => "unknown",
        },
        "iceLocalUsernameFragment": facts.username_fragment,
        "selectedCandidatePairChanges": u32::from(pair.is_some()),
        "selectedCandidatePairId": pair,
        "localCertificateId": "CF1",
        "remoteCertificateId": remote.map(|_| "CF2"),
    }));
}
