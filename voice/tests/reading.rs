//! Reads with the real voice, if `SANDERLING_TEST_VOICE` names a folder with it (or an empty folder
//! for `fetches`). Without that these tests do nothing: the files are too large to be fetched each
//! time.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use sanderling_voice::{Phase, Place, State, Voice, run};

/// Shows why the voice starts anew or gives up.
struct Errors;

impl log::Log for Errors {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with("sanderling")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{}", record.args());
        }
    }

    fn flush(&self) {}
}

/// The voice starts this program again, with its own two arguments.
fn main() {
    let _ = log::set_logger(&Errors).map(|()| log::set_max_level(log::LevelFilter::Warn));
    let arguments: Vec<String> = env::args().collect();
    if let [_, process, token] = &arguments[..]
        && process == sanderling_voice::PROCESS
    {
        return run(token.clone(), || None);
    }
    let Some(folder) = env::var_os("SANDERLING_TEST_VOICE").map(PathBuf::from) else {
        println!("left out: there is no voice");
        return;
    };
    for (name, test) in [
        ("reads_to_the_end", reads_to_the_end as fn(PathBuf)),
        ("pauses_and_jumps", pauses_and_jumps),
        ("stops", stops),
        ("waits_for_the_voice", waits_for_the_voice),
        ("stops_the_download", stops_the_download),
        ("fetches_our_copies", fetches_our_copies),
    ] {
        let started = Instant::now();
        test(folder.clone());
        println!("{name}: ok, {:?}", started.elapsed());
    }
}

struct Reader {
    voice: Voice,
    news: Receiver<()>,
}

impl Reader {
    fn new(folder: PathBuf) -> Self {
        let (sender, news) = channel();
        let voice =
            Voice::new(folder, Box::new(|_, _, _| None), Box::new(move || drop(sender.send(()))));
        Self { voice, news }
    }

    fn until(&self, is_it: impl Fn(&State) -> bool) -> State {
        let started = Instant::now();
        loop {
            let state = self.voice.state();
            if is_it(&state) {
                return state;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "it stays at {state:?}");
            let _ = self.news.recv_timeout(Duration::from_secs(1));
        }
    }
}

fn paragraphs() -> Vec<String> {
    [
        "Small birds",
        "They run along the waves. Then they turn around.",
        "",
        "* * *",
        "That is all they do.",
    ]
    .map(str::to_owned)
    .to_vec()
}

fn is_at(paragraph: usize) -> impl Fn(&State) -> bool {
    move |state| {
        state.phase == Phase::Speaking
            && state.place.as_ref().is_some_and(|place| place.paragraph == paragraph)
    }
}

fn reads_to_the_end(folder: PathBuf) {
    let reader = Reader::new(folder);
    assert!(reader.voice.installed());
    let started = Instant::now();
    reader.voice.set_speed(1.5);
    reader.voice.read(paragraphs(), 0);
    reader.until(|state| state.phase == Phase::Speaking);
    println!("first sound after {:?}", started.elapsed());
    let mut places: Vec<Place> = Vec::new();
    loop {
        let state = reader.until(|state| state.place.as_ref() != places.last());
        match state.place {
            Some(place) => places.push(place),
            None => break assert_eq!(state.phase, Phase::Finished),
        }
    }
    println!("read in {:?}", started.elapsed());
    let place = |paragraph, sentence| Place { paragraph, sentence };
    assert_eq!(places, [place(0, 0..11), place(1, 0..25), place(1, 26..48), place(4, 0..20)]);
    // It takes about as long as somebody needs to say it.
    assert!((3.0..10.0).contains(&started.elapsed().as_secs_f32()));
}

fn pauses_and_jumps(folder: PathBuf) {
    let reader = Reader::new(folder);
    reader.voice.read(paragraphs(), 1);
    let place = reader.until(is_at(1)).place;
    reader.voice.pause();
    assert_eq!(reader.voice.state().phase, Phase::Paused);
    thread::sleep(Duration::from_secs(3));
    assert_eq!((reader.voice.state().phase, reader.voice.state().place), (Phase::Paused, place));
    reader.voice.go_to(4);
    assert_eq!(reader.voice.state().phase, Phase::Paused);
    reader.voice.resume();
    reader.until(is_at(4));
    // Back, with another voice.
    reader.voice.set_voice("hugh");
    reader.voice.go_to(0);
    reader.until(is_at(0));
    reader.voice.go_to(99);
    assert_eq!(reader.voice.state().phase, Phase::Finished);
}

fn stops(folder: PathBuf) {
    let reader = Reader::new(folder);
    reader.voice.read(paragraphs(), 0);
    reader.until(is_at(0));
    reader.voice.stop();
    assert_eq!(reader.voice.state().phase, Phase::Idle);
    thread::sleep(Duration::from_millis(500));
    assert_eq!((reader.voice.state().phase, reader.voice.state().place), (Phase::Idle, None));
    reader.voice.read(paragraphs(), 4);
    reader.until(is_at(4));
}

fn waits_for_the_voice(_: PathBuf) {
    let folder = env::temp_dir().join(format!("sanderling-no-voice-{}", std::process::id()));
    let reader = Reader::new(folder.clone());
    reader.voice.read(paragraphs(), 0);
    assert!(
        matches!(reader.voice.state().phase, Phase::NeedsDownload { bytes } if bytes > 1_000_000)
    );
    reader.voice.download();
    reader.until(|state| matches!(state.phase, Phase::Failed(_)));
    let _ = fs::remove_dir_all(folder);
}

/// Stopping ends the download too, and a second one can follow at once.
fn stops_the_download(_: PathBuf) {
    let folder = env::temp_dir().join(format!("sanderling-stopped-voice-{}", std::process::id()));
    let (sender, ended) = channel();
    let fetch = move |_: &str, _, progress: &dyn Fn(usize) -> bool| {
        while progress(1) {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = sender.send(());
        None
    };
    let voice = Voice::new(folder.clone(), Box::new(fetch), Box::new(|| {}));
    for _ in 0..2 {
        voice.read(paragraphs(), 0);
        voice.download();
        assert!(matches!(voice.state().phase, Phase::Downloading { .. }));
        voice.stop();
        ended.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(voice.state().phase, Phase::Idle);
    }
    let _ = fs::remove_dir_all(folder);
}

/// With the files that are to be published, if `SANDERLING_TEST_MODELS` names a folder with them.
fn fetches_our_copies(_: PathBuf) {
    let Some(copies) = env::var_os("SANDERLING_TEST_MODELS").map(PathBuf::from) else {
        return println!("left out: there are no copies");
    };
    let folder = env::temp_dir().join(format!("sanderling-fetched-voice-{}", std::process::id()));
    let (sender, changes) = channel();
    let fetch = move |address: &str, _, _: &dyn Fn(usize) -> bool| {
        fs::read(copies.join(address.rsplit_once('/')?.1)).ok()
    };
    let changed = move || drop(sender.send(()));
    let voice = Voice::new(folder.clone(), Box::new(fetch), Box::new(changed));
    voice.download();
    while matches!(voice.state().phase, Phase::Downloading { .. }) {
        changes.recv_timeout(Duration::from_secs(30)).unwrap();
    }
    assert_eq!(voice.state().phase, Phase::Idle);
    assert!(voice.installed());
    let _ = fs::remove_dir_all(folder);
}
