//! Talks to another browser and sends back all sound, pictures and messages that it gets.
//!
//! `echo offer|answer [picture.ivf]`. Each line of the input and the output is a JSON object:
//! `{"type": "offer" | "answer", "sdp": "..."}`, `{"candidate": "...", "sdpMid": "0"}`, or on the
//! input `{"stats": true}` and `{"restart": true}`. tests/chromium.js uses it.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, Seek, SeekFrom, Write};
use std::sync::{Arc, mpsc};

use sanderling_calls::relay::{Options, Relay};
use sanderling_calls::*;
use serde_json::{Value, json};

enum Input {
    Line(String),
    Event(Event),
    Stats(Box<Stats>),
}

fn say(value: &Value) {
    println!("{value}");
}

/// VP8 in a file that ffmpeg reads.
struct Ivf(File, u32);

impl Ivf {
    fn write(&mut self, encoded: &Encoded) -> std::io::Result<()> {
        let data = &encoded.data;
        if self.1 == 0 {
            if !encoded.key_frame {
                return Ok(());
            }
            self.0.write_all(b"DKIF\0\0\x20\0VP80")?;
            self.0.write_all(&data[6..10])?;
            self.0.write_all(
                &[90_000u32.to_le_bytes(), 1u32.to_le_bytes(), [0; 4], [0; 4]].concat(),
            )?;
        }
        self.1 += 1;
        self.0.write_all(&(data.len() as u32).to_le_bytes())?;
        self.0.write_all(&encoded.time.to_le_bytes())?;
        self.0.write_all(data)?;
        self.0.seek(SeekFrom::Start(24))?;
        self.0.write_all(&self.1.to_le_bytes())?;
        self.0.seek(SeekFrom::End(0))?;
        Ok(())
    }
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let offers = arguments.next().is_some_and(|role| role == "offer");
    let mut file = arguments
        .next()
        .map(|path| Ivf(File::create(path).unwrap(), 0));

    let relay = Relay::start(Options {
        loopback_for_tests: true,
        ..Options::default()
    })
    .unwrap();
    let mut calls = Calls::start(|inbox| relay.page(move |event| inbox.received(event))).unwrap();
    let (sender, inputs) = mpsc::channel();
    let events = sender.clone();
    let config = Config {
        codecs: usual_codecs(true, true, true),
        ..Config::default()
    };
    let mut peer = calls
        .peer(&config, move |event| _ = events.send(Input::Event(event)))
        .unwrap();
    let lines = sender.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            _ = lines.send(Input::Line(line));
        }
    });

    let stream = ["echo".to_owned()];
    let sound = peer.add_track(Kind::Audio, "sound", &stream).unwrap();
    let picture = peer.add_track(Kind::Video, "picture", &stream).unwrap();
    let ours = peer
        .create_channel(ChannelOptions {
            label: "ours".to_owned(),
            ..Default::default()
        })
        .unwrap();
    if offers {
        peer.set_local(None, "").unwrap();
        say(&json!({ "type": "offer", "sdp": peer.local_description(true).unwrap().sdp }));
    }

    let mut early = Vec::new();
    let mut counts: HashMap<&str, u64> = HashMap::new();
    let mut waits_for_key = true;
    for input in inputs {
        match input {
            Input::Line(line) => {
                let line: Value = serde_json::from_str(&line).unwrap();
                let text = |name: &str| line[name].as_str().unwrap_or_default().to_owned();
                if line["stats"] == true {
                    let sender = sender.clone();
                    peer.handle()
                        .stats(move |stats| _ = sender.send(Input::Stats(Box::new(stats))));
                } else if line["restart"] == true {
                    peer.restart_ice();
                    peer.set_local(None, "").unwrap();
                    say(
                        &json!({ "type": "offer", "sdp": peer.local_description(true).unwrap().sdp }),
                    );
                } else if text("type") == "offer" {
                    peer.set_remote(SdpType::Offer, &text("sdp")).unwrap();
                    peer.set_local(None, "").unwrap();
                    say(
                        &json!({ "type": "answer", "sdp": peer.local_description(false).unwrap().sdp }),
                    );
                } else if text("type") == "answer" {
                    peer.set_remote(SdpType::Answer, &text("sdp")).unwrap();
                } else {
                    early.push(IceCandidate {
                        candidate: text("candidate"),
                        mid: line["sdpMid"].as_str().map(str::to_owned),
                        line: None,
                        username_fragment: None,
                    });
                }
                if peer
                    .remote_description(true)
                    .or(peer.remote_description(false))
                    .is_some()
                {
                    for candidate in early.drain(..) {
                        peer.add_candidate(Some(&candidate)).unwrap();
                    }
                }
            }
            Input::Event(Event::IceCandidate(Some(candidate))) => {
                say(&json!({ "candidate": candidate.candidate, "sdpMid": candidate.mid }));
            }
            Input::Event(Event::Connection(state)) => {
                say(&json!({ "state": format!("{state:?}") }))
            }
            Input::Event(Event::ChannelOpen {
                channel, options, ..
            }) => {
                if channel == ours {
                    peer.handle()
                        .send(ours, false, b"hello from us".to_vec())
                        .unwrap();
                }
                say(&json!({ "channel": options.map(|options| options.label) }));
            }
            Input::Event(Event::ChannelMessage {
                channel,
                binary,
                data,
            }) => {
                *counts.entry("messages").or_default() += 1;
                peer.handle().send(channel, binary, data).unwrap();
            }
            Input::Event(Event::KeyFrameWanted { .. }) => {
                *counts.entry("keyFramesWanted").or_default() += 1;
                if let Some(sending) = peer.sending(picture) {
                    peer.handle()
                        .request_key_frame(Arc::clone(&sending.mid), None);
                }
            }
            Input::Event(Event::Bitrate(bitrate)) => _ = counts.insert("bitrate", bitrate),
            Input::Event(Event::Media(encoded)) => {
                let (name, back) = match encoded.codec {
                    CodecName::Opus => ("opus", sound),
                    CodecName::Vp8 => ("vp8", picture),
                    _ => continue,
                };
                *counts.entry(name).or_default() += 1;
                if name == "vp8" {
                    waits_for_key = !encoded.key_frame && (waits_for_key || !encoded.contiguous);
                    if waits_for_key {
                        continue;
                    }
                    if let Some(file) = &mut file {
                        file.write(&encoded).unwrap();
                    }
                }
                let Some(sending) = peer.sending(back) else {
                    continue;
                };
                let codec = sending
                    .codecs
                    .iter()
                    .find(|known| known.codec.name == encoded.codec);
                if let Some(codec) = codec {
                    let payload = codec.payload;
                    peer.handle().write(Encoded {
                        mid: sending.mid,
                        rid: None,
                        payload,
                        ..encoded
                    });
                }
            }
            Input::Event(Event::Closed) => return,
            Input::Event(_) => {}
            Input::Stats(stats) => {
                say(&json!({ "counts": counts, "stats": format!("{stats:?}") }));
            }
        }
    }
}
