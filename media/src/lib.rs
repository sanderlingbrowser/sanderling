//! Plays video and sound for Sanderling. It takes the place of Servo's own backends, of which
//! one needs GStreamer and the other plays nothing.

mod decode;
mod demux;
mod file;
mod format;
#[cfg(test)]
mod hostile;
#[cfg(not(any(windows, target_os = "macos")))]
mod library;
mod output;
mod player;
mod remote;
mod source;
mod stretch;
mod support;
mod timer;
mod web_audio;

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use servo_base::generic_channel::GenericCallback;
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

pub use crate::player::MediaPlayer;
pub use crate::remote::{Host, use_host};
pub use crate::source::{AppendError, Appended, MediaSource, parser};
pub use crate::support::Type;
use crate::web_audio::WebAudio;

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
        audio_renderer: Option<Arc<Mutex<dyn AudioRenderer>>>,
        gl_context: Box<dyn PlayerGLContext>,
    ) -> Arc<Mutex<dyn Player>> {
        if stream_type == StreamType::Stream {
            // A camera or a call, of which there are none.
            return self.0.create_player(
                id,
                stream_type,
                sender,
                video_renderer,
                audio_renderer,
                gl_context,
            );
        }
        // What would go to an `AudioContext` is heard directly, without its effects.
        Arc::new(Mutex::new(MediaPlayer::new(None, sender, video_renderer)))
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
        self.0.create_stream_and_socket(ty)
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
