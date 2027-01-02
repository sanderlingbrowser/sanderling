//! Plays video and sound for Sanderling. It takes the place of Servo's own backends, of which
//! one needs GStreamer and the other plays nothing.

pub mod call;
mod canvas;
pub mod capabilities;
pub mod capture;
mod decode;
mod demux;
pub mod encode;
mod file;
mod format;
#[cfg(test)]
mod hostile;
mod jitter;
#[cfg(not(any(windows, target_os = "macos")))]
mod library;
mod opus;
mod output;
mod player;
mod protection;
#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/start/card.rs"]
mod pretended;
mod record;
mod remote;
mod resample;
mod shrink;
mod source;
mod stream;
mod stretch;
mod support;
mod tap;
mod timer;
mod track;
mod web_audio;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use servo_base::generic_channel::{GenericCallback, GenericSharedMemoryPool};
use servo_base::id::PipelineId;
use servo_media::audio::context::{AudioContext, AudioContextOptions};
use servo_media::audio::sink::AudioSinkError;
use servo_media::player::audio::AudioRenderer;
use servo_media::player::context::PlayerGLContext;
use servo_media::player::video::VideoFrameRenderer;
use servo_media::player::{Player, PlayerEvent, StreamType};
use servo_media::streams::capture::MediaTrackConstraintSet;
use servo_media::streams::device_monitor::MediaDeviceMonitor;
use servo_media::streams::registry::MediaStreamId;
use servo_media::streams::{MediaOutput, MediaSocket, MediaStreamType};
use servo_media::webrtc::{WebRtcController, WebRtcSignaller};
use servo_media::{Backend, BackendInit, ClientContextId, SupportsMediaType};
use servo_media_dummy::DummyBackend;

pub use crate::canvas::{CanvasFeed, Drawing};
pub use crate::jitter::Resampler;
pub use crate::decode::{hardware_decoding, set_hardware_decoding};
pub use crate::decode::live::{LiveAudio, LiveVideo};
pub use crate::decode::{Failed, Picture, Sound, supports};
pub use crate::format::{Codec, Micros};
pub use crate::output::{
    Lost, Output, allow_speakers, forget_speakers, listen_to_outputs, open_here as open_output,
};
pub use crate::player::MediaPlayer;
pub use crate::protection::{PROTECTED, Protection, protection};
#[cfg(target_os = "linux")]
pub use crate::remote::prepare_card;
pub use crate::record::{Recorded, Recording, RecordingSettings};
pub use crate::remote::{
    Decoders, Host, Job, StartDecoders, prepare_decoders, serve_decoders, use_host,
};
pub use crate::stretch::Stretch;
pub use crate::source::{AppendError, Appended, MediaSource, parser};
pub use crate::stream::StreamPlayer;
pub use crate::support::{Playing, Stream, Type};
pub use crate::tap::Tap;
pub use crate::track::{Feed, Frame, Hint, Listener, Live, LiveSound, StreamTrack, Tracks};
use crate::web_audio::{Socket, WebAudio};

/// For everything but playing files, it does as little as Servo's empty backend.
pub struct SanderlingMedia(DummyBackend);

impl BackendInit for SanderlingMedia {
    fn init() -> Box<dyn Backend> {
        Box::new(Self(DummyBackend))
    }
}

impl Backend for SanderlingMedia {
    fn create_player(
        &self,
        id: &ClientContextId,
        stream_type: StreamType,
        sender: GenericCallback<PlayerEvent>,
        video_renderer: Option<Arc<Mutex<dyn VideoFrameRenderer>>>,
        _: Option<Arc<Mutex<dyn AudioRenderer>>>,
        _: Box<dyn PlayerGLContext>,
    ) -> Arc<Mutex<dyn Player>> {
        if stream_type == StreamType::Stream {
            let player = StreamPlayer::new(page_of(id), Tracks::default(), sender, video_renderer);
            return Arc::new(Mutex::new(player));
        }
        // What would go to an `AudioContext` is heard directly, without its effects.
        Arc::new(Mutex::new(MediaPlayer::new(page_of(id), None, sender, video_renderer)))
    }

    fn can_play_type(&self, media_type: &str) -> SupportsMediaType {
        Type::parse(media_type).support()
    }

    fn create_audiostream(&self) -> MediaStreamId {
        self.0.create_audiostream()
    }

    fn create_videostream(&self) -> MediaStreamId {
        self.0.create_videostream()
    }

    fn create_stream_output(&self) -> Box<dyn MediaOutput> {
        self.0.create_stream_output()
    }

    fn create_stream_and_socket(&self, ty: MediaStreamType) -> (Box<dyn MediaSocket>, MediaStreamId) {
        if ty == MediaStreamType::Video {
            return self.0.create_stream_and_socket(ty);
        }
        let (socket, id) = Socket::new();
        (Box::new(socket), id)
    }

    fn create_audioinput_stream(&self, set: MediaTrackConstraintSet) -> Option<MediaStreamId> {
        self.0.create_audioinput_stream(set)
    }

    fn create_videoinput_stream(&self, set: MediaTrackConstraintSet) -> Option<MediaStreamId> {
        self.0.create_videoinput_stream(set)
    }

    fn create_audio_context(
        &self,
        id: &ClientContextId,
        options: AudioContextOptions,
    ) -> Result<Arc<Mutex<AudioContext>>, AudioSinkError> {
        // It would tell a backend that keeps a list of them when it is gone.
        let (sender, _) = channel();
        let sender = Arc::new(Mutex::new(sender));
        let context = AudioContext::new::<WebAudio>(0, id, sender, options)?;
        Ok(Arc::new(Mutex::new(context)))
    }

    fn create_webrtc(&self, signaller: Box<dyn WebRtcSignaller>) -> WebRtcController {
        self.0.create_webrtc(signaller)
    }

    fn get_device_monitor(&self) -> Box<dyn MediaDeviceMonitor> {
        self.0.get_device_monitor()
    }
}

static PAGES: LazyLock<Mutex<HashMap<ClientContextId, PipelineId>>> = LazyLock::new(Mutex::default);

/// How the players and `AudioContext`s of this page call it. Use this, so that the browser knows
/// which tab the sound is from.
pub fn context_of(page: PipelineId) -> ClientContextId {
    let id = ClientContextId::build(page.namespace_id.0, page.index.0.get());
    PAGES.lock().unwrap_or_else(|error| error.into_inner()).insert(id, page);
    id
}

pub(crate) fn page_of(id: &ClientContextId) -> Option<PipelineId> {
    PAGES.lock().unwrap_or_else(|error| error.into_inner()).get(id).copied()
}

/// How often the sound of another tab is asked for.
const CAPTURE_INTERVAL: Duration = Duration::from_millis(10);
/// The longest piece of sound that a track gets at once.
const LONGEST_PIECE: usize = jitter::RATE as usize / 10;

/// The sound of a tab, for a page of an extension that was given this name with
/// [`capture::grant`]. None if it may not have it. Waits for the browser.
pub fn capture_sound(name: String, page: PipelineId) -> Option<StreamTrack> {
    let captured = remote::host()?.capture(name, page)?;
    let unused = Arc::new(AtomicBool::new(false));
    let is_unused = unused.clone();
    let on_unused = move || is_unused.store(true, Ordering::Relaxed);
    let (track, feed) = StreamTrack::new(MediaStreamType::Audio, on_unused);
    let run = move || {
        let mut before: Micros = 0;
        while !unused.load(Ordering::Relaxed) {
            let Some(frames) = captured.read() else { break };
            for piece in frames.chunks(LONGEST_PIECE) {
                let time = before * format::SECOND / Micros::from(jitter::RATE);
                before += piece.len() as Micros;
                feed.sound(LiveSound { time, samples: piece.to_vec() });
            }
            std::thread::sleep(CAPTURE_INTERVAL);
        }
        // Closes it before anybody hears that it has ended.
        drop(captured);
        drop(feed);
    };
    std::thread::Builder::new().name("SoundCapture".into()).spawn(run).ok()?;
    Some(track)
}

/// Of a picture, if the page does not say, on the longer and the shorter side.
const USUAL_VIEW: (u32, u32) = (1920, 1080);

/// The same for the picture, not larger than `most`, at most so many a second.
pub fn capture_picture(
    name: String,
    page: PipelineId,
    most: (Option<u32>, Option<u32>),
    rate: f64,
) -> Option<(StreamTrack, capture::Surface)> {
    let most = (most.0.unwrap_or(USUAL_VIEW.0), most.1.unwrap_or(USUAL_VIEW.1));
    let (viewed, surface) = remote::host()?.view(name, page, most)?;
    let unused = Arc::new(AtomicBool::new(false));
    let is_unused = unused.clone();
    let on_unused = move || is_unused.store(true, Ordering::Relaxed);
    let (track, feed) = StreamTrack::new(MediaStreamType::Video, on_unused);
    if surface != capture::Surface::Tab {
        track.set_hint(Hint::Detail);
    }
    let interval = Duration::from_secs_f64(1.0 / rate.clamp(1.0, 60.0));
    let run = move || {
        let mut pool = GenericSharedMemoryPool::default();
        let began = Instant::now();
        while !unused.load(Ordering::Relaxed) {
            let started_at = Instant::now();
            let Some(shot) = viewed.read() else { break };
            if let Some(capture::Shot { width, height, data: pixels }) = shot {
                let time = began.elapsed().as_micros() as Micros;
                let (red_first, see_through) = (false, false);
                let drawing = Drawing { width, height, pixels, red_first, see_through };
                if let Some(picture) = canvas::picture(&drawing, time, &mut pool) {
                    feed.picture(Frame { picture, rotation: 0 });
                }
            }
            std::thread::sleep(interval.saturating_sub(started_at.elapsed()));
        }
        drop(viewed);
        drop(feed);
    };
    std::thread::Builder::new().name("PictureCapture".into()).spawn(run).ok()?;
    Some((track, surface))
}
