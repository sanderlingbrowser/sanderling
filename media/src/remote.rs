//! Pages in processes of their own have neither the system's decoders nor a device for sound.
//! It asks its [`Host`] for them, which is in the browser. A page reads files itself and only hands
//! over the samples in them.
//!
//! The browser plays the sound, but does not decode anything either: that is what files are made to
//! attack. Each page process has a process of its own for its decoders ([`serve_decoders`]), which
//! can use nothing of the computer but them. Encoders for calls are there as well. It starts when
//! a page needs the first one, and ends some time after the last. The page and the decoder then talk to each other without the browser.
//!
//! Each decoder and each device has a thread in the other process, and channels which only it uses.
//! It goes when the page closes them. Nothing that a page sends is trusted, and neither is what
//! comes from a process with decoders.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{
    self, GenericCallback, GenericReceiver, GenericSender, GenericSharedMemory,
};
use servo_base::id::PipelineId;

use crate::capture::{self, Gone, Pages, Shot, Surface, Tapped};
use crate::decode::{self, Ability, AudioDecoder, Failed, FromStore, Picture, Sound, VideoDecoder};
use crate::encode::{
    self, AudioEncoder, AudioSettings, EncodedPicture, RawPicture, VideoEncoder, VideoSettings,
};
use crate::format::{Codec, Kind, Micros, Sample, Track};
use crate::output::{self, Lost, Output};
use crate::shrink;
use crate::support;
use crate::web_audio::Frame;

/// How many threads a page process can have here. A video needs three at most.
const MOST_THREADS: usize = 96;
/// The largest side of a picture, and the most pixels: 8K.
const MOST_WIDTH: u32 = 16384;
const MOST_PIXELS: u64 = 8192 * 4352;
const MOST_CONFIG: usize = 1 << 20;
const MOST_DATA: usize = 64 << 20;
const RATES: std::ops::RangeInclusive<u32> = 1000..=768_000;
const MOST_CHANNELS: u32 = 64;

/// How long a process waits for another decoder after its last one. A page that goes on to the next
/// film, or jumps, needs one again at once.
const REST: Duration = Duration::from_secs(15);
/// Of the picture of a screen, on each side.
const LARGEST_VIEW: u32 = 3840;
/// How often the decoders of one page process can crash. After that, it gets no more.
const MOST_CRASHES: u32 = 20;

/// Where a page process gets decoders and sound from. Each process gets one of its own.
#[derive(Clone, Deserialize, Serialize)]
pub struct Host(GenericCallback<Request>);

#[derive(Deserialize, Serialize)]
enum Request {
    /// Which codecs there are decoders for.
    Supported(GenericSender<Vec<Codec>>),
    /// The same for one of them, for [`find`].
    Supports(Codec, GenericSender<bool>),
    Abilities(GenericSender<Vec<Ability>>),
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
        /// Whose sound it is. The host checks that this page is in the process.
        page: Option<PipelineId>,
        /// What the page calls the speaker. The host plays it on the default one if the browser has
        /// not told the tab about that.
        speaker: Option<String>,
        commands: GenericReceiver<OutputCommand>,
        replies: GenericSender<OutputReply>,
    },
    /// Like `Supports`, for encoders.
    Encodes(Codec, GenericSender<bool>),
    /// For both, the first reply says whether there is such an encoder.
    EncodeVideo {
        settings: VideoSettings,
        commands: GenericReceiver<EncoderCommand<(RawPicture, bool), VideoSettings>>,
        replies: GenericSender<EncodedVideoReply>,
    },
    EncodeAudio {
        settings: AudioSettings,
        commands: GenericReceiver<EncoderCommand<Vec<f32>, AudioSettings>>,
        replies: GenericSender<EncodedAudioReply>,
    },
    /// The sound of a tab.
    Capture {
        /// What [`capture::grant`] has returned.
        name: String,
        /// Which page wants it.
        page: PipelineId,
        commands: GenericReceiver<ReadCapture>,
        /// The first one is empty. Closes when there is no more.
        replies: GenericSender<Vec<Frame>>,
    },
    /// The picture of a tab, the screen or a window.
    View {
        name: String,
        page: PipelineId,
        /// The largest size that the page wants.
        most: (u32, u32),
        commands: GenericReceiver<ReadCapture>,
        /// The first one is [`ViewReply::Open`]. Closes when there is no more.
        replies: GenericSender<ViewReply>,
    },
}

/// Asks for what was heard since the last time.
#[derive(Deserialize, Serialize)]
struct ReadCapture;

#[derive(Deserialize, Serialize)]
enum ViewReply {
    Open(Surface),
    /// Nothing has changed.
    Same,
    Shot { width: u32, height: u32, data: GenericSharedMemory },
}

#[derive(Deserialize, Serialize)]
enum EncoderCommand<Input, Settings> {
    /// Has a reply.
    Encode(Input),
    /// Has a reply.
    Set(Settings),
}

type EncodedVideoReply = Result<Vec<EncodedPicture>, String>;
type EncodedAudioReply = Result<Option<Bytes>, String>;

#[derive(Deserialize, Serialize)]
enum DecoderCommand {
    /// Has a reply.
    Decode(Sample),
    /// Has a reply. Only for sound: how much is missing, and the sample after that.
    Conceal(Micros, Option<Bytes>),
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

    pub(crate) fn abilities(&self) -> Vec<Ability> {
        let Some((sender, receiver)) = generic_channel::channel() else {
            return Vec::new();
        };
        let sent = self.0.send(Request::Abilities(sender));
        sent.ok().and_then(|()| receiver.recv().ok()).unwrap_or_default()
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

    pub(crate) fn can_encode(&self, codec: Codec) -> bool {
        let Some((sender, receiver)) = generic_channel::channel() else {
            return false;
        };
        let sent = self.0.send(Request::Encodes(codec, sender));
        sent.is_ok() && receiver.recv().unwrap_or(false)
    }

    pub(crate) fn video_encoder(
        &self,
        settings: &VideoSettings,
    ) -> Result<Box<dyn VideoEncoder>, Failed> {
        let (remote, commands, replies) = Remote::new().ok_or_else(gone)?;
        let settings = *settings;
        self.0
            .send(Request::EncodeVideo { settings, commands, replies })
            .map_err(|_| gone())?;
        let opened: EncodedVideoReply = remote.reply().ok_or_else(gone)?;
        opened.map_err(Failed)?;
        Ok(Box::new(remote))
    }

    pub(crate) fn audio_encoder(
        &self,
        settings: &AudioSettings,
    ) -> Result<Box<dyn AudioEncoder>, Failed> {
        let (remote, commands, replies) = Remote::new().ok_or_else(gone)?;
        let settings = *settings;
        self.0
            .send(Request::EncodeAudio { settings, commands, replies })
            .map_err(|_| gone())?;
        let opened: EncodedAudioReply = remote.reply().ok_or_else(gone)?;
        opened.map_err(Failed)?;
        Ok(Box::new(remote))
    }

    /// None if the host does not allow any more of them.
    pub(crate) fn output(
        &self,
        rate: u32,
        page: Option<PipelineId>,
        speaker: Option<String>,
    ) -> Option<Box<dyn Output>> {
        let (remote, commands, replies) = Remote::new()?;
        self.0.send(Request::Output { rate, page, speaker, commands, replies }).ok()?;
        matches!(remote.reply()?, OutputReply::Opened).then(|| Box::new(remote) as _)
    }

    /// None if the page may not have it.
    pub(crate) fn capture(&self, name: String, page: PipelineId) -> Option<Captured> {
        let (remote, commands, replies) = Remote::new()?;
        self.0.send(Request::Capture { name, page, commands, replies }).ok()?;
        remote.reply()?;
        Some(Captured(remote))
    }

    /// None if the page may not have it.
    pub(crate) fn view(
        &self,
        name: String,
        page: PipelineId,
        most: (u32, u32),
    ) -> Option<(Viewed, Surface)> {
        let (remote, commands, replies) = Remote::new()?;
        self.0.send(Request::View { name, page, most, commands, replies }).ok()?;
        match remote.reply()? {
            ViewReply::Open(surface) => Some((Viewed(remote), surface)),
            _ => None,
        }
    }
}

/// The picture of something, until this is dropped.
pub(crate) struct Viewed(Remote<ReadCapture, ViewReply>);

impl Viewed {
    /// None if there is no more. Waits a moment for something new.
    pub(crate) fn read(&self) -> Option<Option<Shot>> {
        match self.0.ask(ReadCapture)? {
            ViewReply::Shot { width, height, data }
                if data.len() as u64 == u64::from(width) * u64::from(height) * 4 =>
            {
                Some(Some(Shot { width, height, data: Bytes::from_owner(Shared(data)) }))
            },
            _ => Some(None),
        }
    }
}

struct Shared(GenericSharedMemory);

impl AsRef<[u8]> for Shared {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// The sound of a tab, until this is dropped.
pub(crate) struct Captured(Remote<ReadCapture, Vec<Frame>>);

impl Captured {
    /// What was heard since the last time. None if there is no more.
    pub(crate) fn read(&self) -> Option<Vec<Frame>> {
        self.0.ask(ReadCapture)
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

    fn conceal(
        &mut self,
        missing: Micros,
        next: Option<&Bytes>,
        out: &mut Sound,
    ) -> Result<(), Failed> {
        let reply = self.ask(DecoderCommand::Conceal(missing, next.cloned()));
        *out = reply.ok_or_else(gone)?.map_err(Failed)?;
        Ok(())
    }

    fn flush(&mut self) {
        let _ = self.commands.send(DecoderCommand::Flush);
    }
}

impl VideoEncoder for Remote<EncoderCommand<(RawPicture, bool), VideoSettings>, EncodedVideoReply> {
    fn encode(
        &mut self,
        picture: &RawPicture,
        key: bool,
        out: &mut Vec<EncodedPicture>,
    ) -> Result<(), Failed> {
        let reply = self.ask(EncoderCommand::Encode((picture.clone(), key)));
        out.extend(reply.ok_or_else(gone)?.map_err(Failed)?);
        Ok(())
    }

    fn set(&mut self, settings: &VideoSettings) -> Result<(), Failed> {
        let reply = self.ask(EncoderCommand::Set(*settings));
        reply.ok_or_else(gone)?.map(drop).map_err(Failed)
    }
}

impl AudioEncoder for Remote<EncoderCommand<Vec<f32>, AudioSettings>, EncodedAudioReply> {
    fn encode(&mut self, samples: &[f32]) -> Result<Option<Bytes>, Failed> {
        let reply = self.ask(EncoderCommand::Encode(samples.to_vec()));
        reply.ok_or_else(gone)?.map_err(Failed)
    }

    fn set(&mut self, settings: &AudioSettings) -> Result<(), Failed> {
        let reply = self.ask(EncoderCommand::Set(*settings));
        reply.ok_or_else(gone)?.map(drop).map_err(Failed)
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

/// A process with decoders. It has to end when this is dropped.
pub struct Decoders {
    pub jobs: GenericSender<Job>,
    pub process: Box<dyn Send>,
}

/// Starts such a process, which has to call [`serve_decoders`] with the other end of
/// [`Decoders::jobs`].
pub type StartDecoders = Box<dyn Fn() -> Option<Decoders> + Send + Sync>;

/// Something that a process with decoders has to do.
#[derive(Deserialize, Serialize)]
pub struct Job {
    request: Request,
    /// Where the decoders are that the process does not find by itself.
    store: Vec<(Codec, Vec<FromStore>)>,
    /// Hears when it is done. Closes without that if the process has crashed.
    done: GenericSender<()>,
}

/// The process with the decoders of one page process.
struct Helper {
    start: StartDecoders,
    state: Mutex<HelperState>,
    /// When another job comes.
    news: Condvar,
}

#[derive(Default)]
struct HelperState {
    running: Option<Decoders>,
    /// How many were started, to tell them apart.
    started: u64,
    crashes: u32,
    /// Jobs that are not done, and all there ever were.
    active: usize,
    jobs: u64,
}

impl Helper {
    fn state(&self) -> MutexGuard<'_, HelperState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Lets the process do this, and waits until it is done. False if it crashed.
    fn run(&self, request: Request) -> bool {
        let Some((done, is_done)) = generic_channel::channel() else {
            return false;
        };
        let store = from_the_store(&request);
        let started = {
            let mut state = self.state();
            if state.running.is_none() {
                if state.crashes >= MOST_CRASHES {
                    log::warn!("The decoders of a page have crashed too often");
                    return false;
                }
                state.running = (self.start)();
                state.started += 1;
            }
            let Some(running) = &state.running else {
                return false;
            };
            // If this fails, nobody will say that it is done.
            let _ = running.jobs.send(Job { request, store, done });
            state.active += 1;
            state.jobs += 1;
            self.news.notify_all();
            state.started
        };
        let is_fine = is_done.recv().is_ok();
        let mut state = self.state();
        state.active -= 1;
        if !is_fine && state.started == started && state.running.is_some() {
            log::warn!("The decoders of a page have crashed");
            state.crashes += 1;
            state.running = None;
        }
        is_fine
    }

    /// Ends the process if nobody needs it for a while.
    fn rest(&self) {
        let state = self.state();
        let jobs = state.jobs;
        let is_idle = |state: &mut HelperState| {
            state.active == 0 && state.jobs == jobs && state.running.is_some()
        };
        let waited = self.news.wait_timeout_while(state, REST, is_idle);
        let (mut state, _) = waited.unwrap_or_else(|error| error.into_inner());
        let running = is_idle(&mut state).then(|| state.running.take());
        drop(state);
        drop(running);
    }
}

/// Decodes what the browser asks for, until the browser closes the channel. This is all that a
/// process with decoders does.
pub fn serve_decoders(jobs: GenericReceiver<Job>) {
    /// Also after a panic, which only concerns one decoder.
    struct Done(GenericSender<()>);

    impl Drop for Done {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    while let Ok(Job { request, store, done }) = jobs.recv() {
        let done = Done(done);
        for (codec, found) in store {
            decode::use_store(codec, found);
        }
        let _ = thread::Builder::new().name("Decoder".into()).spawn(move || {
            let _done = done;
            // The browser keeps those.
            if !stays_here(&request) {
                serve(request, &Pages::default());
            }
        });
    }
}

/// Call this before the process gives up its rights: on Linux, the decoders are libraries, some of
/// which load others when they are first used.
pub fn prepare_decoders() {
    decode::prepare();
    encode::prepare();
}

/// On Linux: opens the graphics card, so that the decoders can use it. Returns whether they can.
///
/// The process has to do this before it gives up its rights, but after [`prepare_decoders`]. The
/// driver of the card is a lot of code that also starts threads, so there should already be no way
/// to the files of the user: `sanderling_sandbox::confine_to_drivers`.
#[cfg(target_os = "linux")]
pub fn prepare_card() -> bool {
    decode::prepare_card()
}

/// What the graphics card can decode. All page processes get the same answer, which is kept.
fn abilities(helper: &Helper) -> Vec<Ability> {
    static ANSWER: Mutex<Option<Vec<Ability>>> = Mutex::new(None);
    if !decode::hardware_decoding() {
        return Vec::new();
    }
    let answer = || ANSWER.lock().unwrap_or_else(|error| error.into_inner());
    let known = answer().clone();
    if let Some(known) = known {
        return known;
    }
    let Some((sender, receiver)) = generic_channel::channel() else {
        return Vec::new();
    };
    helper.run(Request::Abilities(sender));
    let Ok(abilities) = receiver.recv() else {
        return Vec::new();
    };
    // The page that caused this could have taken over the process, and others hear the answer.
    let abilities = support::common_sizes(&abilities);
    *answer() = Some(abilities.clone());
    abilities
}

/// Whether there is an encoder. All page processes get the same answer, which is kept.
fn encodes(codec: Codec, helper: &Helper) -> bool {
    static ANSWERS: Mutex<[Option<bool>; 8]> = Mutex::new([None; 8]);
    let answers = || ANSWERS.lock().unwrap_or_else(|error| error.into_inner());
    let known = answers()[codec as usize];
    if let Some(answer) = known {
        return answer;
    }
    let Some((sender, receiver)) = generic_channel::channel() else {
        return false;
    };
    helper.run(Request::Encodes(codec, sender));
    let Ok(answer) = receiver.recv() else {
        return false;
    };
    answers()[codec as usize] = Some(answer);
    answer
}

/// The decoders of these come from Microsoft's store. The browser tells the locked-in process where
/// they are.
const FROM_THE_STORE: &[Codec] = if cfg!(windows) {
    &[Codec::Vp8, Codec::Vp9, Codec::Av1, Codec::Hevc]
} else {
    &[]
};
/// The browser uses these itself if they do not work there. No others, ever.
const ALSO_HERE: &[Codec] = if cfg!(windows) { &[Codec::Vp8, Codec::Vp9, Codec::Av1] } else { &[] };

/// Where Windows has the decoders for this request, as far as they are among those. This is looked
/// up once.
fn from_the_store(request: &Request) -> Vec<(Codec, Vec<FromStore>)> {
    static FOUND: [OnceLock<Vec<FromStore>>; FROM_THE_STORE.len()] =
        [const { OnceLock::new() }; FROM_THE_STORE.len()];
    let wanted = match request {
        Request::Supports(codec, _) => Some(*codec),
        Request::Video { track, .. } => Some(track.codec),
        // This is about all of them.
        Request::Abilities(_) => None,
        _ => return Vec::new(),
    };
    let its = FROM_THE_STORE.iter().zip(&FOUND);
    its.filter(|(codec, _)| wanted.is_none_or(|wanted| wanted == **codec))
        .map(|(codec, found)| (*codec, found.get_or_init(|| decode::list_store(*codec)).clone()))
        .collect()
}

/// Where there is a decoder.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Found {
    Nowhere,
    /// In the locked-in process.
    Apart,
    /// Only here. All others are never used here, whatever that process says.
    Here,
}

/// Looks for a decoder. All page processes get the same answer, which is kept.
fn find(codec: Codec, helper: &Helper) -> Found {
    static ANSWERS: Mutex<[Option<Found>; 8]> = Mutex::new([None; 8]);
    let answers = || ANSWERS.lock().unwrap_or_else(|error| error.into_inner());
    let known = answers()[codec as usize];
    if let Some(answer) = known {
        return answer;
    }
    let Some((sender, receiver)) = generic_channel::channel() else {
        return Found::Nowhere;
    };
    helper.run(Request::Supports(codec, sender));
    let Ok(is_apart) = receiver.recv() else {
        return Found::Nowhere;
    };
    let answer = choose(codec, is_apart, decode::supports_here);
    if answer == Found::Here {
        log::warn!("The locked-in process has no decoder for {codec:?}, so the browser decodes it");
    }
    answers()[codec as usize] = Some(answer);
    answer
}

fn choose(codec: Codec, is_apart: bool, is_here: impl FnOnce(Codec) -> bool) -> Found {
    if is_apart {
        Found::Apart
    } else if ALSO_HERE.contains(&codec) && is_here(codec) {
        Found::Here
    } else {
        Found::Nowhere
    }
}

impl Host {
    /// Makes this process the host of one page process. Costs next to nothing until it is used.
    /// Without `start`, this process decodes as well. `pages` are all pages in that process.
    pub fn new(start: Option<StartDecoders>, pages: Pages) -> Option<Self> {
        let threads = Arc::new(AtomicUsize::new(0));
        let helper = start.map(|start| {
            Arc::new(Helper { start, state: Default::default(), news: Condvar::new() })
        });
        GenericCallback::new(move |request| {
            // What cannot be read is not from a working page. Its channels close, and it hears that.
            let Ok(request) = request else { return };
            let Some(place) = Place::take(&threads) else {
                log::warn!("A page wants too many decoders");
                return;
            };
            let thread = thread::Builder::new().name("MediaHost".into());
            let (helper, pages) = (helper.clone(), pages.clone());
            let _ = thread.spawn(move || {
                match (helper, request) {
                    (None, request) => serve(request, &pages),
                    (_, request) if stays_here(&request) => {
                        serve(request, &pages);
                    },
                    (Some(helper), Request::Supported(answer)) => {
                        let mut codecs = Vec::from(Codec::COMPRESSED);
                        codecs.retain(|&codec| find(codec, &helper) != Found::Nowhere);
                        let _ = answer.send(codecs);
                        drop(place);
                        helper.rest();
                    },
                    (Some(helper), Request::Supports(codec, answer)) => {
                        let _ = answer.send(find(codec, &helper) != Found::Nowhere);
                        drop(place);
                        helper.rest();
                    },
                    (Some(helper), Request::Encodes(codec, answer)) => {
                        let _ = answer.send(encodes(codec, &helper));
                        drop(place);
                        helper.rest();
                    },
                    (Some(helper), Request::Abilities(answer)) => {
                        let _ = answer.send(abilities(&helper));
                        drop(place);
                        helper.rest();
                    },
                    (Some(helper), mut request) => {
                        if let Request::Video { by_processor, .. } = &mut request {
                            *by_processor |= !decode::hardware_decoding();
                        }
                        let is_here = matches!(&request, Request::Video { track, .. }
                            if ALSO_HERE.contains(&track.codec)
                                && find(track.codec, &helper) == Found::Here);
                        if is_here {
                            serve(request, &pages);
                        } else {
                            helper.run(request);
                        }
                        drop(place);
                        helper.rest();
                    },
                }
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

/// Whether the browser does this itself, and not a process with decoders.
fn stays_here(request: &Request) -> bool {
    matches!(request, Request::Output { .. } | Request::Capture { .. } | Request::View { .. })
}

fn serve(request: Request, pages: &Pages) {
    match request {
        Request::Supported(answer) => {
            let all = Codec::COMPRESSED.into_iter();
            let _ = answer.send(all.filter(|&codec| decode::supports_here(codec)).collect());
        },
        Request::Supports(codec, answer) => {
            let _ = answer.send(decode::supports_here(codec));
        },
        Request::Abilities(answer) => {
            let _ = answer.send(support::common_sizes(&decode::abilities_here()));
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
        Request::Output { rate, page, speaker, commands, replies } => {
            if RATES.contains(&rate) {
                let tab = pages.webview(page);
                let device = speaker
                    .zip(tab)
                    .and_then(|(speaker, tab)| output::device_of(Some(tab), &speaker));
                let output = Tapped::new(output::open_here(rate, device), rate, tab);
                serve_output(Box::new(output), rate, commands, replies);
            }
        },
        Request::Capture { name, page, commands, replies } => {
            let Some(tap) = capture::open(&name, page, pages) else { return };
            if replies.send(Vec::new()).is_err() {
                return;
            }
            while let Ok(ReadCapture) = commands.recv() {
                if tap.has_ended() || replies.send(tap.read()).is_err() {
                    return;
                }
            }
        },
        Request::View { name, page, most, commands, replies } => {
            let Some(view) = capture::open_view(&name, page, pages) else { return };
            let most = (most.0.clamp(2, LARGEST_VIEW), most.1.clamp(2, LARGEST_VIEW));
            let Some(mut grabber) = view.grabber(most) else { return };
            if replies.send(ViewReply::Open(view.surface())).is_err() {
                return;
            }
            let mut seen = 0;
            while let Ok(ReadCapture) = commands.recv() {
                let shot = match &mut grabber {
                    Some(grabber) => match grabber.grab() {
                        Ok(shot) => shot.map(Arc::new),
                        Err(Gone) => return,
                    },
                    None => view.next(&mut seen),
                };
                if view.has_ended() {
                    return;
                }
                let reply = shot.map_or(ViewReply::Same, |shot| {
                    let (width, height) = shrink::size((shot.width, shot.height), most);
                    let length = width as usize * height as usize * 4;
                    let write = |out: &mut [u8]| shrink::write(&shot, (width, height), out);
                    let data = GenericSharedMemory::filled(length, write);
                    ViewReply::Shot { width, height, data }
                });
                if replies.send(reply).is_err() {
                    return;
                }
            }
        },
        Request::Encodes(codec, answer) => {
            let _ = answer.send(encode::can_encode_here(codec));
        },
        // The encoders check the settings and pictures themselves.
        Request::EncodeVideo { settings, commands, replies } => {
            let run = |encoder: &mut Box<dyn VideoEncoder>, command| {
                let mut out = Vec::new();
                match command {
                    EncoderCommand::Encode((picture, key)) => encoder.encode(&picture, key, &mut out)?,
                    EncoderCommand::Set(settings) => encoder.set(&settings)?,
                }
                Ok(out)
            };
            serve_encoder(encode::video_here(&settings), Vec::new(), run, commands, replies);
        },
        Request::EncodeAudio { settings, commands, replies } => {
            type Command = EncoderCommand<Vec<f32>, AudioSettings>;
            let run = |encoder: &mut Box<dyn AudioEncoder>, command: Command| match command {
                EncoderCommand::Encode(samples) => encoder.encode(&samples),
                EncoderCommand::Set(settings) => encoder.set(&settings).map(|()| None),
            };
            serve_encoder(encode::audio_here(&settings), None, run, commands, replies);
        },
    }
}

/// Whether videos can be so large.
pub(crate) fn fits(width: u32, height: u32) -> bool {
    width.max(height) <= MOST_WIDTH && u64::from(width) * u64::from(height) <= MOST_PIXELS
}

fn check(track: &Track, kind: Kind) -> Result<(), Failed> {
    let fits = match kind {
        Kind::Video => self::fits(track.width, track.height),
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
            DecoderCommand::Decode(_) | DecoderCommand::Conceal(..) => {
                Err(Failed("The host refuses this sample".into()))
            },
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
            DecoderCommand::Conceal(missing, next) => {
                decoder.conceal(missing, next.as_ref(), &mut sound).map_err(|error| error.0)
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

fn serve_encoder<Encoder, Command, Reply>(
    encoder: Result<Encoder, Failed>,
    opened: Reply,
    run: impl Fn(&mut Encoder, Command) -> Result<Reply, Failed>,
    commands: GenericReceiver<Command>,
    replies: GenericSender<Result<Reply, String>>,
) where
    Command: Serialize + for<'de> Deserialize<'de>,
    Reply: Serialize + for<'de> Deserialize<'de>,
{
    let mut encoder = match encoder {
        Ok(encoder) => encoder,
        Err(error) => {
            let _ = replies.send(Err(error.0));
            return;
        },
    };
    if replies.send(Ok(opened)).is_err() {
        return;
    }
    while let Ok(command) = commands.recv() {
        if replies.send(run(&mut encoder, command).map_err(|error| error.0)).is_err() {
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

    use servo_base::id::{BrowsingContextId, PipelineNamespace, PipelineNamespaceId, WebViewId};

    use super::*;

    fn track(codec: Codec, width: u32) -> Track {
        let config = Bytes::from_static(&[0xff; 40]);
        Track { id: 1, codec, config, width, height: 100, sample_rate: 48000, channels: 2, alpha: false, live: false }
    }

    #[test]
    fn nonsense_is_refused() {
        let host = Host::new(None, Pages::default()).unwrap();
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
        assert!(host.output(0, None, None).is_none());
        assert!(host.output(u32::MAX, None, None).is_none());

        // What a decoder does not understand is an error of that decoder, and no more.
        let bad = |pts| Sample { pts, duration: 0, key: true, data: vec![0x5a; 5000].into(), alpha: None };
        for codec in [Codec::H264, Codec::Hevc, Codec::Vp8, Codec::Vp9, Codec::Av1] {
            if let Ok(mut decoder) = host.video(&track(codec, 100), true) {
                let mut pictures = Vec::new();
                let _ = decoder.decode(&bad(0), &mut pictures);
                assert!(decoder.decode(&bad(i64::MIN), &mut pictures).is_err());
                decoder.flush();
                let _ = decoder.finish(&mut pictures);
            }
        }
        assert!(host.output(48000, None, None).is_some());
    }

    #[test]
    fn says_what_it_supports() {
        let host = Host::new(None, Pages::default()).unwrap();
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
        let host = Host::new(None, Pages::default()).unwrap();
        let mut outputs: Vec<_> = (0..MOST_THREADS).map(|_| host.output(48000, None, None).unwrap()).collect();
        assert!(host.output(48000, None, None).is_none());
        assert!(Host::new(None, Pages::default()).unwrap().output(48000, None, None).is_some());
        outputs.truncate(50);
        thread::sleep(Duration::from_millis(200));
        assert!(host.output(48000, None, None).is_some());
    }

    #[test]
    fn too_much_sound_ends_a_device() {
        let host = Host::new(None, Pages::default()).unwrap();
        let mut output = host.output(1000, None, None).unwrap();
        output.start();
        assert!(output.room().unwrap() > 0);
        output.write(&[[0.0; 2]; 100]).unwrap();
        assert!(output.delay() > Duration::ZERO);
        output.write(&[[0.0; 2]; 1001]).unwrap();
        assert!(output.room().is_err());
    }

    #[test]
    fn only_decoders_from_the_store_are_used_here() {
        for codec in [Codec::H264, Codec::Hevc, Codec::Aac, Codec::Opus] {
            assert_eq!(choose(codec, false, |_| true), Found::Nowhere);
            assert_eq!(choose(codec, true, |_| true), Found::Apart);
        }
        let expected = if cfg!(windows) { Found::Here } else { Found::Nowhere };
        for codec in [Codec::Vp9, Codec::Av1] {
            assert_eq!(choose(codec, false, |_| true), expected);
            assert_eq!(choose(codec, false, |_| false), Found::Nowhere);
            assert_eq!(choose(codec, true, |_| unreachable!()), Found::Apart);
        }
    }

    #[test]
    fn the_locked_in_process_hears_of_decoders_from_the_store() {
        let codecs = |request: &Request| -> Vec<Codec> {
            from_the_store(request).iter().map(|(codec, _)| *codec).collect()
        };
        let (sender, _receiver) = generic_channel::channel().unwrap();
        // The answer to this is kept, so it has to be right the first time.
        assert_eq!(codecs(&Request::Abilities(sender)), FROM_THE_STORE);
        let (sender, _receiver) = generic_channel::channel().unwrap();
        let expected = if cfg!(windows) { vec![Codec::Hevc] } else { Vec::new() };
        assert_eq!(codecs(&Request::Supports(Codec::Hevc, sender)), expected);
        let (sender, _receiver) = generic_channel::channel().unwrap();
        assert_eq!(codecs(&Request::Supports(Codec::H264, sender)), []);
    }

    #[test]
    fn the_sound_of_a_tab() {
        PipelineNamespace::install(PipelineNamespaceId(7));
        let (tab, popup) = (WebViewId::mock_for_testing(BrowsingContextId::new()), PipelineId::new());
        let page = PipelineId::new();
        let (tabs, extensions) = (Pages::default(), Pages::default());
        tabs.opened(page, tab, "https://example.com".into());
        extensions.opened(popup, WebViewId::mock_for_testing(BrowsingContextId::new()), "chrome-extension://a".into());
        let of_tab = Host::new(None, tabs.clone()).unwrap();
        let of_extension = Host::new(None, extensions.clone()).unwrap();
        let mut output = of_tab.output(44100, Some(page), None).unwrap();
        // It gives the speed, whatever the device does.
        let mut play = |captured: &Captured| -> (usize, f32) {
            let begin = std::time::Instant::now();
            output.start();
            let (mut count, mut loudest) = (0, 0.0_f32);
            while begin.elapsed() < Duration::from_millis(600) {
                let room = output.room().unwrap().min(2000);
                output.write(&vec![[0.5, -0.5]; room]).unwrap();
                thread::sleep(Duration::from_millis(10));
                let frames = captured.read().unwrap();
                count += frames.len();
                loudest = frames.iter().fold(loudest, |loudest, frame| loudest.max(frame[0]));
                assert!(frames.iter().all(|frame| frame[0] == -frame[1]));
            }
            (count, loudest)
        };

        let grant = |origin: &str| capture::grant(capture::Source::Tab(tab), origin.into());
        assert!(of_extension.capture("a guess".into(), popup).is_none());
        assert!(of_extension.capture(grant("chrome-extension://b"), popup).is_none());
        // A process cannot speak for the pages of another.
        let name = grant("chrome-extension://a");
        assert!(of_tab.capture(name.clone(), popup).is_none());
        assert!(!capture::is_captured(tab));
        let captured = of_extension.capture(name.clone(), popup).unwrap();
        assert!(capture::is_captured(tab));
        let (count, loudest) = play(&captured);
        assert!((25_000..40_000).contains(&count), "{count} frames in 0.6 s");
        assert!((loudest - 0.5).abs() < 0.05, "{loudest}");
        assert!(of_extension.capture(name, popup).is_none(), "it was used");
        let name = grant("chrome-extension://a");
        assert!(of_extension.capture(name, popup).is_none(), "one at a time");
        drop(captured);
        thread::sleep(Duration::from_millis(100));
        assert!(!capture::is_captured(tab));

        // It ends with the page that has it, and with the tab.
        let captured = of_extension.capture(grant("chrome-extension://a"), popup).unwrap();
        extensions.closed(popup);
        assert!(captured.read().is_none());
        extensions.opened(popup, WebViewId::mock_for_testing(BrowsingContextId::new()), "chrome-extension://a".into());
        let captured = of_extension.capture(grant("chrome-extension://a"), popup).unwrap();
        capture::end(tab);
        assert!(captured.read().is_none());
        assert!(!capture::is_captured(tab));
    }

    #[test]
    fn the_picture_of_a_tab_and_of_a_window() {
        struct Film(u8);
        impl capture::Grab for Film {
            fn grab(&mut self) -> Result<Option<Shot>, Gone> {
                self.0 += 1;
                let data = Bytes::from(vec![self.0; 400 * 200 * 4]);
                (self.0 < 4).then_some(Some(Shot { width: 400, height: 200, data })).ok_or(Gone)
            }
        }

        PipelineNamespace::install(PipelineNamespaceId(8));
        let webview = || WebViewId::mock_for_testing(BrowsingContextId::new());
        let (tab, popup) = (webview(), PipelineId::new());
        let extensions = Pages::default();
        let origin = || String::from("chrome-extension://view");
        extensions.opened(popup, webview(), origin());
        let host = Host::new(None, extensions.clone()).unwrap();
        let most = (1920, 1080);
        let shot = |shade: u8| Shot { width: 64, height: 32, data: vec![shade; 64 * 32 * 4].into() };

        assert!(host.view("a guess".into(), popup, most).is_none());
        let name = capture::grant(capture::Source::Tab(tab), origin());
        let (view, surface) = host.view(name.clone(), popup, most).unwrap();
        assert_eq!(surface, Surface::Tab);
        // The same name is good for the sound too, once.
        let sound = host.capture(name.clone(), popup).unwrap();
        assert!(host.capture(name.clone(), popup).is_none());
        assert!(host.view(name, popup, most).is_none());
        drop(sound);
        assert!(capture::is_captured(tab) && capture::is_seen(tab));
        assert!(view.read().unwrap().is_none());
        capture::show(tab, shot(7));
        capture::show(webview(), shot(9));
        let seen = view.read().unwrap().unwrap();
        assert_eq!((seen.width, seen.height, seen.data[0]), (64, 32, 7));
        assert!(view.read().unwrap().is_none(), "nothing is new");
        capture::end(tab);
        assert!(view.read().is_none());
        assert!(!capture::is_seen(tab));

        let window = || {
            capture::Source::Outside(Arc::new(capture::Outside {
                surface: Surface::Window,
                name: "A film".into(),
                open: Box::new(|_| Some(Box::new(Film(0)))),
            }))
        };
        let (view, surface) =
            host.view(capture::grant(window(), origin()), popup, (100, 100)).unwrap();
        assert_eq!(surface, Surface::Window);
        let seen = view.read().unwrap().unwrap();
        assert_eq!((seen.width, seen.height, seen.data[0]), (100, 50, 1));
        assert!(host.capture(capture::grant(window(), origin()), popup).is_none(), "no sound");
        view.read().unwrap();
        view.read().unwrap();
        assert!(view.read().is_none(), "it was closed");

        // The user can end it.
        let (view, _) = host.view(capture::grant(window(), origin()), popup, most).unwrap();
        let shown = capture::outside().into_iter().filter(|it| it.origin == origin());
        shown.for_each(|it| capture::stop(it.id));
        assert!(view.read().is_none());
        assert!(capture::outside().iter().all(|it| it.origin != origin()));
    }
}
