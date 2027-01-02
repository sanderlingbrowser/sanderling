//! The process that turns text into sound. It gets everything through its channels: it can open no
//! files, has no network, and ends with all its memory when nobody listens any more.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;

use ipc_channel::ipc::{IpcReceiver, IpcSender, IpcSharedMemory};
use ptts::preprocess::Lang;
use ptts::synth::{DeviceKind, Quant, SpeechOptions, Synth, SynthBuilder};
use ptts::tts_model::TTSConfig;
use serde::{Deserialize, Serialize};

use crate::tokenizer::Tokenizer;

/// What the browser wants from it.
#[derive(Deserialize, Serialize)]
pub(crate) enum Job {
    /// The first one.
    Load(Model, IpcSender<Answer>),
    /// A voice, as its file has it. It stays.
    Voice(String, Vec<u8>),
    Speak {
        number: u64,
        voice: String,
        text: String,
    },
    /// Nobody wants to hear the texts before this number any more.
    Skip(u64),
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Model {
    pub config: Vec<u8>,
    pub tokenizer: Vec<u8>,
    pub weights: IpcSharedMemory,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) enum Answer {
    /// Mono.
    Sound { number: u64, samples: Vec<f32> },
    /// All sound of this text has been sent, which can be none.
    Done { number: u64 },
    /// It cannot speak at all.
    Failed(String),
}

/// Until the browser closes its end.
pub(crate) fn serve(jobs: &IpcReceiver<Job>) {
    let Ok(Job::Load(model, answers)) = jobs.recv() else {
        return;
    };
    let skipped = Arc::new(AtomicU64::new(0));
    let (sender, work) = mpsc::channel();
    let worker = {
        let skipped = skipped.clone();
        thread::Builder::new().name("Voice".into()).spawn(move || {
            if let Err(error) = speak(model, &work, &answers, &skipped) {
                let _ = answers.send(Answer::Failed(error));
            }
        })
    };
    if worker.is_err() {
        return;
    }
    while let Ok(job) = jobs.recv() {
        match job {
            Job::Skip(number) => skipped.store(number, Ordering::Relaxed),
            job => {
                if sender.send(job).is_err() {
                    return;
                }
            }
        }
    }
}

fn load(model: Model) -> Result<Synth, String> {
    let config: TTSConfig =
        serde_json::from_slice(&model.config).map_err(|error| error.to_string())?;
    SynthBuilder::new(config, "", Lang::En)
        .gguf(model.weights.to_vec())
        .tokenizer(Box::new(Tokenizer::new(&model.tokenizer)?))
        .device(DeviceKind::Cpu)
        .quant(Quant::Q80)
        .build()
        .map_err(|error| error.to_string())
}

fn speak(
    model: Model,
    work: &mpsc::Receiver<Job>,
    answers: &IpcSender<Answer>,
    skipped: &AtomicU64,
) -> Result<(), String> {
    let mut synth = load(model)?;
    for job in work {
        match job {
            Job::Voice(name, file) => {
                let (samples, channels, frames) = read_voice(&file)?;
                synth
                    .add_voice_from_latents(&name, &samples, channels, frames)
                    .map_err(|error| error.to_string())?;
            }
            Job::Speak { number, voice, text } => {
                let is_wanted = || number >= skipped.load(Ordering::Relaxed);
                // The same text always sounds the same.
                let options = SpeechOptions::default().voice(voice);
                let stream = is_wanted().then(|| synth.stream_with(&text, &options));
                match stream {
                    Some(Ok(stream)) => {
                        for samples in stream {
                            // A sentence that goes wrong is no reason to stop reading.
                            let Ok(samples) = samples else {
                                log::warn!("a sentence was not read to its end");
                                break;
                            };
                            let is_heard = is_wanted()
                                && answers.send(Answer::Sound { number, samples }).is_ok();
                            if !is_heard {
                                break;
                            }
                        }
                    }
                    Some(Err(error)) => log::warn!("a sentence was left out: {error}"),
                    None => {}
                }
                if answers.send(Answer::Done { number }).is_err() {
                    return Ok(());
                }
            }
            Job::Load(..) | Job::Skip(_) => {}
        }
    }
    Ok(())
}

/// Reads the only tensor of a file in the format "safetensors": its numbers, and its size without
/// the first dimension, which is 1.
fn read_voice(file: &[u8]) -> Result<(Vec<f32>, usize, usize), String> {
    #[derive(Deserialize)]
    struct Tensor {
        dtype: String,
        shape: [usize; 3],
        data_offsets: [usize; 2],
    }

    #[derive(Deserialize)]
    struct Header {
        speaker_wavs: Tensor,
    }

    let wrong = || "this is not a voice".to_owned();
    let (length, rest) = file.split_first_chunk().ok_or_else(wrong)?;
    let length = usize::try_from(u64::from_le_bytes(*length)).map_err(|_| wrong())?;
    let (header, data) = rest.split_at_checked(length).ok_or_else(wrong)?;
    let header: Header = serde_json::from_slice(header).map_err(|_| wrong())?;
    let Tensor { dtype, shape: [one, channels, frames], data_offsets: [start, end] } =
        header.speaker_wavs;
    let data = data.get(start..end).ok_or_else(wrong)?;
    let size = channels.checked_mul(frames).and_then(|size| size.checked_mul(4));
    if dtype != "F32" || one != 1 || size != Some(data.len()) {
        return Err(wrong());
    }
    let (numbers, _) = data.as_chunks();
    Ok((numbers.iter().map(|number| f32::from_le_bytes(*number)).collect(), channels, frames))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(header: &str, data: &[u8]) -> Vec<u8> {
        [&(header.len() as u64).to_le_bytes(), header.as_bytes(), data].concat()
    }

    #[test]
    fn voices() {
        let header = r#"{"speaker_wavs":{"dtype":"F32","shape":[1,2,1],"data_offsets":[0,8]}}"#;
        let data = [1.0_f32.to_le_bytes(), 2.0_f32.to_le_bytes()].concat();
        assert_eq!(read_voice(&file(header, &data)), Ok((vec![1.0, 2.0], 2, 1)));
        assert!(read_voice(&file(header, &data[..7])).is_err());
        assert!(read_voice(&file(&header.replace("2,1", "9,1"), &data)).is_err());
        assert!(read_voice(&u64::MAX.to_le_bytes()).is_err());
        assert!(read_voice(b"").is_err());
    }
}
