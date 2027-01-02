//! Sound and pictures of calls. A [`Sender`] encodes what a [`StreamTrack`] gives, and a
//! [`Receiver`] decodes what comes and feeds it to a track. Each has a thread of its own, since
//! encoders and decoders make one wait. The connection itself is in `sanderling-calls`.
//!
//! Nothing queues up: what comes too late, or too fast, is left out.

mod buffer;
mod receive;
mod send;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Instant;

use sanderling_calls::{CodecName, Event, Handle, Kind};
use servo_media::streams::MediaStreamType;

pub use self::receive::{Received, Receiver};
pub use self::send::{Sender, Sent, Source};
use crate::format::Codec;
use crate::track::StreamTrack;

/// What `getCapabilities()` says, and what is offered. The answer is kept, since it can take a
/// moment to find out what the system has.
pub fn call_codecs() -> &'static [sanderling_calls::Codec] {
    static CODECS: OnceLock<Vec<sanderling_calls::Codec>> = OnceLock::new();
    CODECS.get_or_init(|| {
        let decodes = crate::supports(Codec::H264);
        sanderling_calls::usual_codecs(crate::encode::can_encode(Codec::H264), decodes, false)
    })
}

fn codec(name: CodecName) -> Option<Codec> {
    Some(match name {
        CodecName::Opus => Codec::Opus,
        CodecName::Vp8 => Codec::Vp8,
        CodecName::Vp9 => Codec::Vp9,
        CodecName::H264 => Codec::H264,
        _ => return None,
    })
}

fn kind_of(kind: MediaStreamType) -> Kind {
    match kind {
        MediaStreamType::Audio => Kind::Audio,
        MediaStreamType::Video => Kind::Video,
    }
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// All senders and receivers of one connection. Clones are the same.
#[derive(Clone, Default)]
pub struct CallMedia(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    senders: Vec<Weak<send::Shared>>,
    receivers: Vec<Weak<receive::Shared>>,
    /// What the network takes, if that is known.
    bitrate: Option<u64>,
    /// What was asked for last.
    wanted: u64,
    /// By the names of streams.
    clocks: HashMap<String, Weak<Clock>>,
}

/// Before the network was tried.
const FIRST_BITRATE: u64 = 300_000;

impl CallMedia {
    /// Takes the events that are about sound and pictures, and gives back the others. It does not
    /// wait for anything, as the thread of the calls must not.
    pub fn hear(&self, event: Event) -> Option<Event> {
        match event {
            Event::Media(encoded) => {
                let receivers = self.receivers();
                if let Some(receiver) = receivers.iter().find(|receiver| receiver.is(&encoded.mid)) {
                    receiver.take(encoded);
                }
            },
            Event::KeyFrameWanted { mid, rid } => {
                if let Some(sender) = self.senders().iter().find(|sender| sender.is(&mid)) {
                    sender.want_key(rid);
                }
            },
            Event::Bitrate(bitrate) => {
                lock(&self.0).bitrate = Some(bitrate);
                self.share();
            },
            other => return Some(other),
        }
        None
    }

    pub fn sender(&self, kind: MediaStreamType, handle: &Handle) -> Sender {
        let sender = Sender::new(kind_of(kind), handle.clone(), self.clone());
        let mut state = lock(&self.0);
        state.senders.retain(|sender| sender.strong_count() > 0);
        state.senders.push(Arc::downgrade(sender.shared()));
        sender
    }

    /// `on_media` is called on another thread whenever something comes after there was nothing.
    /// The page has the track before that.
    pub fn receiver(
        &self,
        kind: MediaStreamType,
        handle: &Handle,
        on_media: impl Fn() + Send + Sync + 'static,
    ) -> (Receiver, StreamTrack) {
        let (receiver, track) = Receiver::new(kind, handle.clone(), Box::new(on_media));
        let mut state = lock(&self.0);
        state.receivers.retain(|receiver| receiver.strong_count() > 0);
        state.receivers.push(Arc::downgrade(receiver.shared()));
        (receiver, track)
    }

    /// Which name a receiver has in packets, and the stream with which its track is kept together.
    /// Without a name nothing comes.
    pub fn set_receiver(&self, receiver: &Receiver, mid: Option<Arc<str>>, stream: Option<&str>) {
        let clock = stream.map(|stream| {
            let mut state = lock(&self.0);
            state.clocks.retain(|_, clock| clock.strong_count() > 0);
            let known = state.clocks.get(stream).and_then(Weak::upgrade);
            known.unwrap_or_else(|| {
                let clock = Arc::new(Clock::default());
                state.clocks.insert(stream.to_owned(), Arc::downgrade(&clock));
                clock
            })
        });
        receiver.shared().set(mid, clock);
    }

    fn senders(&self) -> Vec<Arc<send::Shared>> {
        lock(&self.0).senders.iter().filter_map(Weak::upgrade).collect()
    }

    fn receivers(&self) -> Vec<Arc<receive::Shared>> {
        lock(&self.0).receivers.iter().filter_map(Weak::upgrade).collect()
    }

    /// Divides what the network takes among the senders. Sound is small and comes first.
    fn share(&self) {
        let senders = self.senders();
        let wants: Vec<_> = senders.iter().map(|sender| (sender.kind, sender.wanted())).collect();
        let total: u64 = wants.iter().map(|(_, wanted)| wanted).sum();
        let (mut left, tell) = {
            let mut state = lock(&self.0);
            // A little more, since packets have more in them than this.
            let wanted = total + total / 8;
            let is_news = wanted.abs_diff(state.wanted) * 20 > state.wanted;
            if is_news {
                state.wanted = wanted;
            }
            (state.bitrate.unwrap_or(FIRST_BITRATE), (is_news && wanted > 0).then_some(wanted))
        };
        if let (Some(wanted), Some(sender)) = (tell, senders.first()) {
            sender.handle.want_bitrate(wanted);
        }
        left -= left / 12;
        let of = |kind| wants.iter().filter(move |want| want.0 == kind).map(|want| want.1).sum::<u64>();
        for kind in [Kind::Audio, Kind::Video] {
            let all = of(kind).max(1);
            let part = if kind == Kind::Audio && of(Kind::Video) > 0 { left / 2 } else { left };
            for (sender, (_, wanted)) in
                senders.iter().zip(&wants).filter(|(sender, _)| sender.kind == kind)
            {
                let given = (u128::from(*wanted) * u128::from(part) / u128::from(all)) as u64;
                sender.give(given.min(*wanted));
            }
            left -= all.min(part);
        }
    }
}

/// Keeps the sound and the pictures of a stream together.
#[derive(Default)]
struct Clock(Mutex<ClockState>);

#[derive(Default)]
struct ClockState {
    /// Which moment of the other side, in seconds, can be heard, and since when.
    playing: Option<(Instant, f64)>,
    /// How much longer sound has to wait for the pictures, in seconds.
    behind: f64,
}

/// Pictures that take so much longer than sound are late anyway.
const MOST_BEHIND: f64 = 0.4;

impl Clock {
    fn plays(&self, now: Instant, moment: f64) {
        lock(&self.0).playing = Some((now, moment));
    }

    fn behind(&self) -> f64 {
        lock(&self.0).behind
    }

    /// In how many seconds the sound of this moment is heard, if there is any sound. If that was
    /// before now, sound waits longer from now on.
    fn until(&self, now: Instant, moment: f64) -> Option<f64> {
        let mut state = lock(&self.0);
        let (at, playing) = state.playing?;
        let since = now.saturating_duration_since(at).as_secs_f64();
        if since > 0.5 {
            state.behind = 0.0;
            return None;
        }
        let until = moment - playing - since;
        // People do not see a difference of less than this.
        state.behind = if until < -0.04 {
            (state.behind - until / 10.0).min(MOST_BEHIND)
        } else if until > 0.02 {
            (state.behind - 0.001).max(0.0)
        } else {
            state.behind
        };
        Some(until)
    }
}
