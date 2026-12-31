//! Pages in processes of their own have neither the system's decoders nor a device for sound.
//! Another process has them: the [`Host`], which is the browser. A page reads files itself and only
//! hands over the samples in them.
//!
//! Each decoder and each device has a thread in the host, and channels which only it uses. It goes
//! when the page closes them. Nothing that a page sends is trusted. The host does not need to be the
//! browser: whoever calls [`Host::new`] is.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{self, GenericCallback, GenericReceiver, GenericSender};

use crate::decode::{self, AudioDecoder, Failed, Picture, Sound, VideoDecoder};
use crate::format::{Codec, Kind, Sample, Track};
use crate::output::{self, Lost, Output};

/// How many threads a page process can have here. A video needs three at most.
const MOST_THREADS: usize = 96;
/// The largest side of a picture, and the most pixels: 8K.
const MOST_WIDTH: u32 = 16384;
const MOST_PIXELS: u64 = 8192 * 4352;
const MOST_CONFIG: usize = 1 << 20;
const MOST_DATA: usize = 64 << 20;
const RATES: std::ops::RangeInclusive<u32> = 1000..=768_000;
const MOST_CHANNELS: u32 = 64;

/// Where a page process gets decoders and sound from. Each process gets one of its own.
#[derive(Clone, Deserialize, Serialize)]
pub struct Host(GenericCallback<Request>);

#[derive(Deserialize, Serialize)]
enum Request {
    /// Which codecs there are decoders for.
    Supported(GenericSender<Vec<Codec>>),
    Video {
        track: Track,
        by_processor: bool,
        commands: GenericReceiver<DecoderCommand>,
        /// The first one says whether there is such a decoder.
        replies: GenericSender<VideoReply>,
    },
    Audio {
        track: Track,
        commands: GenericReceiver<DecoderCommand>,
        replies: GenericSender<AudioReply>,
    },
    Output {
        rate: u32,
        commands: GenericReceiver<OutputCommand>,
        replies: GenericSender<OutputReply>,
    },
}

#[derive(Deserialize, Serialize)]
enum DecoderCommand {
    /// Has a reply.
    Decode(Sample),
    /// Has a reply. Only for pictures.
    Finish,
    Flush,
}

/// Pictures can come before an error.
type VideoReply = (Vec<Picture>, Option<String>);
type AudioReply = Result<Sound, String>;

#[derive(Deserialize, Serialize)]
enum OutputCommand {
    /// Has a reply.
    Room,
    /// Has a reply.
    Delay,
    Write(Vec<[f32; 2]>),
    Start,
    Stop,
    Clear,
}

#[derive(Deserialize, Serialize)]
enum OutputReply {
    Opened,
    /// None if the device is gone.
    Room(Option<usize>),
    Delay(Duration),
}

static HOST: OnceLock<Mutex<Host>> = OnceLock::new();
/// The answer to [`Request::Supported`], until somebody looks at it.
static ANSWER: Mutex<Option<GenericReceiver<Vec<Codec>>>> = Mutex::new(None);

/// Call this in a page process before there is a page.
pub fn use_host(host: Host) {
    // Pages for videos ask about every codec while they load, and stand still until they know. The
    // host tries each decoder, which takes it 0.2 seconds in all the first time.
    *ANSWER.lock().unwrap_or_else(|error| error.into_inner()) = host.ask_what_is_supported();
    let _ = HOST.set(Mutex::new(host));
}

/// The codecs that the host has decoders for. None if this process has decoders itself.
pub(crate) fn supported() -> Option<&'static [Codec]> {
    static SUPPORTED: OnceLock<Vec<Codec>> = OnceLock::new();
    HOST.get()?;
    Some(SUPPORTED.get_or_init(|| {
        let answer = ANSWER.lock().unwrap_or_else(|error| error.into_inner()).take();
        answer.and_then(|answer| answer.recv().ok()).unwrap_or_default()
    }))
}

/// None if this process has decoders and sound itself.
pub(crate) fn host() -> Option<Host> {
    HOST.get().map(|host| host.lock().unwrap_or_else(|error| error.into_inner()).clone())
}

// The page's side.

impl Host {
    fn ask_what_is_supported(&self) -> Option<GenericReceiver<Vec<Codec>>> {
        let (sender, receiver) = generic_channel::channel()?;
        self.0.send(Request::Supported(sender)).ok()?;
        Some(receiver)
    }

    pub(crate) fn video(
        &self,
        track: &Track,
        by_processor: bool,
    ) -> Result<Box<dyn VideoDecoder>, Failed> {
        let (remote, commands, replies) = Remote::new().ok_or_else(gone)?;
        let track = track.clone();
        self.0
            .send(Request::Video { track, by_processor, commands, replies })
            .map_err(|_| gone())?;
        let (_, error) = remote.reply().ok_or_else(gone)?;
        match error {
            Some(error) => Err(Failed(error)),
            None => Ok(Box::new(remote)),
        }
    }

    pub(crate) fn audio(&self, track: &Track) -> Result<Box<dyn AudioDecoder>, Failed> {
        let (remote, commands, replies) = Remote::new().ok_or_else(gone)?;
        let track = track.clone();
        self.0
            .send(Request::Audio { track, commands, replies })
            .map_err(|_| gone())?;
        let opened: AudioReply = remote.reply().ok_or_else(gone)?;
        opened.map_err(Failed)?;
        Ok(Box::new(remote))
    }

    /// None if the host does not allow any more of them.
    pub(crate) fn output(&self, rate: u32) -> Option<Box<dyn Output>> {
        let (remote, commands, replies) = Remote::new()?;
        self.0.send(Request::Output { rate, commands, replies }).ok()?;
        matches!(remote.reply()?, OutputReply::Opened).then(|| Box::new(remote) as _)
    }
}

fn gone() -> Failed {
    Failed("There is no decoder".into())
}

/// Something in the host.
struct Remote<Command, Reply>
where
    Command: Serialize,
    Reply: Serialize + for<'de> Deserialize<'de>,
{
    commands: GenericSender<Command>,
    replies: GenericReceiver<Reply>,
}

impl<Command, Reply> Remote<Command, Reply>
where
    Command: Serialize + for<'de> Deserialize<'de>,
    Reply: Serialize + for<'de> Deserialize<'de>,
{
    /// With the host's ends.
    fn new() -> Option<(Self, GenericReceiver<Command>, GenericSender<Reply>)> {
        let (commands, host_commands) = generic_channel::channel()?;
        let (host_replies, replies) = generic_channel::channel()?;
        Some((Self { commands, replies }, host_commands, host_replies))
    }

    fn reply(&self) -> Option<Reply> {
        self.replies.recv().ok()
    }

    fn ask(&self, command: Command) -> Option<Reply> {
        self.commands.send(command).ok()?;
        self.reply()
    }
}

impl Remote<DecoderCommand, VideoReply> {
    fn pictures(&self, command: DecoderCommand, out: &mut Vec<Picture>) -> Result<(), Failed> {
        let (pictures, error) = self.ask(command).ok_or_else(gone)?;
        out.extend(pictures);
        error.map_or(Ok(()), |error| Err(Failed(error)))
    }
}

impl VideoDecoder for Remote<DecoderCommand, VideoReply> {
    fn decode(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> Result<(), Failed> {
        self.pictures(DecoderCommand::Decode(sample.clone()), out)
    }

    fn finish(&mut self, out: &mut Vec<Picture>) -> Result<(), Failed> {
        self.pictures(DecoderCommand::Finish, out)
    }

    fn flush(&mut self) {
        let _ = self.commands.send(DecoderCommand::Flush);
    }
}

impl AudioDecoder for Remote<DecoderCommand, AudioReply> {
    fn decode(&mut self, sample: &Sample, out: &mut Sound) -> Result<(), Failed> {
        let reply = self.ask(DecoderCommand::Decode(sample.clone()));
        *out = reply.ok_or_else(gone)?.map_err(Failed)?;
        Ok(())
    }

    fn flush(&mut self) {
        let _ = self.commands.send(DecoderCommand::Flush);
    }
}

impl Output for Remote<OutputCommand, OutputReply> {
    fn room(&mut self) -> Result<usize, Lost> {
        match self.ask(OutputCommand::Room) {
            Some(OutputReply::Room(Some(room))) => Ok(room),
            _ => Err(Lost),
        }
    }

    fn write(&mut self, frames: &[[f32; 2]]) -> Result<(), Lost> {
        // If the device is gone, the next `room` says so.
        self.commands
            .send(OutputCommand::Write(frames.to_vec()))
            .map_err(|_| Lost)
    }

    fn delay(&mut self) -> Duration {
        match self.ask(OutputCommand::Delay) {
            Some(OutputReply::Delay(delay)) => delay,
            _ => Duration::ZERO,
        }
    }

    fn start(&mut self) {
        let _ = self.commands.send(OutputCommand::Start);
    }

    fn stop(&mut self) {
        let _ = self.commands.send(OutputCommand::Stop);
    }

    fn clear(&mut self) {
        let _ = self.commands.send(OutputCommand::Clear);
    }
}

// The host's side.

impl Host {
    /// Makes this process the host of one page process. Costs next to nothing until it is used.
    pub fn new() -> Option<Self> {
        let threads = Arc::new(AtomicUsize::new(0));
        GenericCallback::new(move |request| {
            // What cannot be read is not from a working page. Its channels close, and it hears that.
            let Ok(request) = request else { return };
            let Some(place) = Place::take(&threads) else {
                log::warn!("A page wants too many decoders");
                return;
            };
            let thread = thread::Builder::new().name("MediaHost".into());
            let _ = thread.spawn(move || {
                serve(request);
                drop(place);
            });
        })
        .ok()
        .map(Self)
    }
}

/// One of the threads that a page process can have.
struct Place(Arc<AtomicUsize>);

impl Place {
    fn take(threads: &Arc<AtomicUsize>) -> Option<Self> {
        let place = Self(threads.clone());
        (threads.fetch_add(1, Ordering::Relaxed) < MOST_THREADS).then_some(place)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn serve(request: Request) {
    match request {
        Request::Supported(answer) => {
            let all = Codec::COMPRESSED.into_iter();
            let _ = answer.send(all.filter(|&codec| decode::supports_here(codec)).collect());
        },
        Request::Video { track, by_processor, commands, replies } => {
            let decoder = check(&track, Kind::Video)
                .and_then(|()| decode::video_here(&track, by_processor));
            match decoder {
                Ok(decoder) => serve_video(decoder, commands, replies),
                Err(error) => _ = replies.send((Vec::new(), Some(error.0))),
            }
        },
        Request::Audio { track, commands, replies } => {
            let decoder = check(&track, Kind::Audio).and_then(|()| decode::audio_here(&track));
            match decoder {
                Ok(decoder) => serve_audio(decoder, commands, replies),
                Err(error) => _ = replies.send(Err(error.0)),
            }
        },
        Request::Output { rate, commands, replies } => {
            if RATES.contains(&rate) {
                serve_output(output::open_here(rate), rate, commands, replies);
            }
        },
    }
}

fn check(track: &Track, kind: Kind) -> Result<(), Failed> {
    let fits = match kind {
        Kind::Video => {
            track.width <= MOST_WIDTH
                && track.height <= MOST_WIDTH
                && u64::from(track.width) * u64::from(track.height) <= MOST_PIXELS
        },
        // It may only be known from the first sample.
        Kind::Audio => {
            (track.sample_rate == 0 || RATES.contains(&track.sample_rate))
                && track.channels <= MOST_CHANNELS
        },
    };
    // Samples that are not compressed do not need to come here.
    if fits && track.codec.kind() == kind && track.codec != Codec::Pcm
        && track.config.len() <= MOST_CONFIG
    {
        Ok(())
    } else {
        Err(Failed("The host refuses this track".into()))
    }
}

/// A sample that decoders can be given.
fn is_fine(sample: &Sample) -> bool {
    // Decoders calculate with these, some in tenths of microseconds.
    let limit = i64::MAX / 1000;
    sample.data.len() <= MOST_DATA
        && (-limit..limit).contains(&sample.pts)
        && (0..limit).contains(&sample.duration)
}

fn serve_video(
    mut decoder: Box<dyn VideoDecoder>,
    commands: GenericReceiver<DecoderCommand>,
    replies: GenericSender<VideoReply>,
) {
    if replies.send((Vec::new(), None)).is_err() {
        return;
    }
    while let Ok(command) = commands.recv() {
        let mut pictures = Vec::new();
        let result = match command {
            DecoderCommand::Decode(sample) if is_fine(&sample) => {
                decoder.decode(&sample, &mut pictures)
            },
            DecoderCommand::Decode(_) => Err(Failed("The host refuses this sample".into())),
            DecoderCommand::Finish => decoder.finish(&mut pictures),
            DecoderCommand::Flush => {
                decoder.flush();
                continue;
            },
        };
        if replies.send((pictures, result.err().map(|error| error.0))).is_err() {
            return;
        }
    }
}

fn serve_audio(
    mut decoder: Box<dyn AudioDecoder>,
    commands: GenericReceiver<DecoderCommand>,
    replies: GenericSender<AudioReply>,
) {
    if replies.send(Ok(Sound::default())).is_err() {
        return;
    }
    while let Ok(command) = commands.recv() {
        let mut sound = Sound::default();
        let result = match command {
            DecoderCommand::Decode(sample) if is_fine(&sample) => {
                decoder.decode(&sample, &mut sound).map_err(|error| error.0)
            },
            DecoderCommand::Decode(_) | DecoderCommand::Finish => {
                Err("The host refuses this sample".into())
            },
            DecoderCommand::Flush => {
                decoder.flush();
                continue;
            },
        };
        if replies.send(result.map(|()| sound)).is_err() {
            return;
        }
    }
}

fn serve_output(
    mut output: Box<dyn Output>,
    rate: u32,
    commands: GenericReceiver<OutputCommand>,
    replies: GenericSender<OutputReply>,
) {
    if replies.send(OutputReply::Opened).is_err() {
        return;
    }
    let mut is_lost = false;
    while let Ok(command) = commands.recv() {
        let reply = match command {
            OutputCommand::Room => {
                let room = if is_lost { None } else { output.room().ok() };
                OutputReply::Room(room)
            },
            OutputCommand::Delay => OutputReply::Delay(output.delay()),
            OutputCommand::Write(frames) => {
                // More than a second never fits.
                is_lost |= frames.len() > rate as usize || output.write(&frames).is_err();
                continue;
            },
            OutputCommand::Start => {
                output.start();
                continue;
            },
            OutputCommand::Stop => {
                output.stop();
                continue;
            },
            OutputCommand::Clear => {
                output.clear();
                continue;
            },
        };
        if replies.send(reply).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;

    fn track(codec: Codec, width: u32) -> Track {
        let config = Bytes::from_static(&[0xff; 40]);
        Track { id: 1, codec, config, width, height: 100, sample_rate: 48000, channels: 2, alpha: false }
    }

    #[test]
    fn nonsense_is_refused() {
        let host = Host::new().unwrap();
        for track in [
            track(Codec::H264, u32::MAX),
            track(Codec::Pcm, 100),
            track(Codec::Aac, 100),
            Track { height: MOST_WIDTH, ..track(Codec::Vp9, MOST_WIDTH) },
            Track { config: vec![0; MOST_CONFIG + 1].into(), ..track(Codec::Vp9, 100) },
        ] {
            assert!(host.video(&track, true).is_err(), "{track:?}");
        }
        assert!(host.audio(&track(Codec::Vp9, 100)).is_err());
        assert!(host.audio(&Track { sample_rate: 1, ..track(Codec::Aac, 0) }).is_err());
        assert!(host.output(0).is_none());
        assert!(host.output(u32::MAX).is_none());

        // What a decoder does not understand is an error of that decoder, and no more.
        let bad = |pts| Sample { pts, duration: 0, key: true, data: vec![0x5a; 5000].into(), alpha: None };
        for codec in [Codec::H264, Codec::Vp8, Codec::Vp9, Codec::Av1] {
            if let Ok(mut decoder) = host.video(&track(codec, 100), true) {
                let mut pictures = Vec::new();
                let _ = decoder.decode(&bad(0), &mut pictures);
                assert!(decoder.decode(&bad(i64::MIN), &mut pictures).is_err());
                decoder.flush();
                let _ = decoder.finish(&mut pictures);
            }
        }
        assert!(host.output(48000).is_some());
    }

    #[test]
    fn says_what_it_supports() {
        let host = Host::new().unwrap();
        let ask = || host.ask_what_is_supported().unwrap().recv().unwrap();
        let first = ask();
        for codec in Codec::COMPRESSED {
            assert_eq!(first.contains(&codec), decode::supports_here(codec), "{codec:?}");
        }
        assert!(!first.contains(&Codec::Pcm));
        // It knows the answer now, so no page has to wait for the decoders again.
        let started = std::time::Instant::now();
        for _ in 0..20 {
            assert_eq!(ask(), first);
        }
        assert!(started.elapsed() < Duration::from_millis(200), "{:?}", started.elapsed());
    }

    #[test]
    fn a_page_has_a_limit() {
        let host = Host::new().unwrap();
        let mut outputs: Vec<_> = (0..MOST_THREADS).map(|_| host.output(48000).unwrap()).collect();
        assert!(host.output(48000).is_none());
        assert!(Host::new().unwrap().output(48000).is_some());
        outputs.truncate(50);
        thread::sleep(Duration::from_millis(200));
        assert!(host.output(48000).is_some());
    }

    #[test]
    fn too_much_sound_ends_a_device() {
        let host = Host::new().unwrap();
        let mut output = host.output(1000).unwrap();
        output.start();
        assert!(output.room().unwrap() > 0);
        output.write(&[[0.0; 2]; 100]).unwrap();
        assert!(output.delay() > Duration::ZERO);
        output.write(&[[0.0; 2]; 1001]).unwrap();
        assert!(output.room().is_err());
    }
}
