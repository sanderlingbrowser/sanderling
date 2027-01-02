//! Listens to a sound server that this starts for itself, with a microphone that hears a tone.
//! It needs `pulseaudio` and `pactl`, and does nothing where they are missing.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use sanderling_capture::{Effects, Kind, Microphone, Problem, Sound, devices, watch};

struct Server(Child, PathBuf);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn start() -> Option<Server> {
    use std::os::unix::fs::PermissionsExt;
    let folder = std::env::temp_dir().join(format!("sanderling-pulse-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::set_permissions(&folder, PermissionsExt::from_mode(0o700)).unwrap();
    let socket = folder.join("socket");
    let unix = format!(
        "module-native-protocol-unix auth-anonymous=1 socket={}",
        socket.display()
    );
    let server = Command::new("pulseaudio")
        .args([
            "-n",
            "--daemonize=no",
            "--use-pid-file=no",
            "--exit-idle-time=-1",
        ])
        .args(["-L", &unix, "-L", "module-null-sink sink_name=speaker"])
        .args([
            "-L",
            "module-sine-source source_name=voice frequency=440 rate=44100",
        ])
        .env("XDG_RUNTIME_DIR", &folder)
        .env("HOME", &folder)
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let server = Server(server, folder.clone());
    // SAFETY: this test is alone in its program, and has no other thread yet.
    unsafe {
        std::env::set_var("PULSE_SERVER", format!("unix:{}", socket.display()));
        std::env::set_var("XDG_RUNTIME_DIR", &folder);
        std::env::remove_var("SANDERLING_PRETEND_DEVICES");
    }
    let begin = Instant::now();
    while !pactl(&folder, &["info"])? {
        assert!(
            begin.elapsed() < Duration::from_secs(20),
            "the server does not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Some(server)
}

fn pactl(folder: &Path, words: &[&str]) -> Option<bool> {
    let mut command = Command::new("pactl");
    command.args(words).env("HOME", folder);
    command.stdout(Stdio::null()).stderr(Stdio::null());
    Some(command.status().ok()?.success())
}

#[test]
fn microphones() {
    let Some(server) = start() else {
        return eprintln!("there is no PulseAudio");
    };
    let microphones = || -> Vec<_> {
        let devices = devices().into_iter();
        devices
            .filter(|device| device.kind == Kind::Microphone)
            .collect()
    };
    let found = microphones();
    // What the speaker plays is not among them.
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].id, "voice");
    assert!(found[0].is_default);
    let speakers = devices();
    let speaker = speakers.iter().find(|device| device.kind == Kind::Speaker);
    assert_eq!(speaker.unwrap().id, "speaker");

    let (sender, sounds) = channel();
    let (send_end, end) = channel();
    let microphone = Microphone::open(
        Some("voice"),
        Effects {
            echo_cancellation: false,
            noise_suppression: false,
            auto_gain: false,
        },
        move |sound: Sound| drop(sender.send(sound)),
        move |problem| drop(send_end.send(problem)),
    )
    .unwrap();
    let start = Instant::now();
    // A tenth of a second to settle, and a half to count. (This source hurries at first.)
    let heard: Vec<Sound> = sounds.iter().skip(10).take(50).collect();
    assert!(start.elapsed() < Duration::from_secs(5));
    let step = usize::from(microphone.channels());
    let tone: Vec<f32> = heard
        .iter()
        .flat_map(|sound| sound.data.iter().step_by(step).copied())
        .collect();
    assert_eq!(tone.len(), 24_000);
    let ups = tone
        .windows(2)
        .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
        .count();
    assert!((217..=223).contains(&ups), "{ups}");

    let (sender, changes) = channel();
    let watch = watch(move || {
        let _ = sender.send(());
    });
    assert!(
        pactl(
            &server.1,
            &["load-module", "module-sine-source", "source_name=second"]
        )
        .unwrap()
    );
    changes.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(microphones().len(), 2);
    drop(watch);

    // Unplugged.
    assert!(end.try_recv().is_err());
    let all = ["unload-module", "module-sine-source"];
    assert!(pactl(&server.1, &all).unwrap());
    assert_eq!(
        end.recv_timeout(Duration::from_secs(5)),
        Ok(Problem::NotFound)
    );
    drop(microphone);
    let gone = |id| Microphone::open(id, Effects::default(), |_| {}, |_| {}).err();
    assert_eq!(gone(Some("voice")), Some(Problem::NotFound));
    assert_eq!(gone(Some("speaker.monitor")), Some(Problem::NotFound));
    assert_eq!(gone(None), Some(Problem::NotFound));
}
