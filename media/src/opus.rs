//! Opus, with an encoder and decoder in Rust. Calls use it on every system, as only our own decoder
//! can be told that a packet is missing.

use bytes::Bytes;
use opus_pure::{Application, Error, OpusDecoder, OpusEncoder};

use crate::decode::{AudioDecoder, Failed, Sound};
use crate::encode::{AudioEncoder, AudioSettings, PACKET};
use crate::format::{Micros, SECOND, Sample, Track};

const RATE: u32 = 48_000;
/// The most samples of a channel in a packet, and in a gap: 120 ms.
const LONGEST: usize = 5760;
/// The shortest frame there is, 2.5 ms. Gaps are filled in multiples of it.
const SHORTEST: usize = 120;
/// No packet of one stream is larger: 48 frames of at most 1275 bytes, but the standard also
/// limits their time.
const MOST_DATA: usize = 1276 * 48;

impl From<Error> for Failed {
    fn from(error: Error) -> Self {
        Failed(format!("Opus: {error}"))
    }
}

pub struct Encoder {
    encoder: OpusEncoder,
    settings: AudioSettings,
    clean: Vec<f32>,
}

impl Encoder {
    pub fn new(settings: &AudioSettings) -> Result<Self, Failed> {
        if !(1..=2).contains(&settings.channels) {
            return Err(Failed(format!("Opus with {} channels", settings.channels)));
        }
        let kind = if settings.speech { Application::Voip } else { Application::Audio };
        let encoder = OpusEncoder::new(RATE as i32, settings.channels as usize, kind)?;
        let mut encoder = Self { encoder, settings: *settings, clean: Vec::new() };
        encoder.apply();
        Ok(encoder)
    }

    fn apply(&mut self) {
        let settings = &self.settings;
        self.encoder.bitrate_bps = settings.bitrate.clamp(6_000, 510_000) as i32;
        self.encoder.use_inband_fec = settings.fec;
        self.encoder.packet_loss_perc = settings.loss.min(100) as i32;
        self.encoder.use_dtx = settings.dtx;
    }
}

impl AudioEncoder for Encoder {
    fn encode(&mut self, samples: &[f32]) -> Result<Option<Bytes>, Failed> {
        if samples.len() != PACKET * self.settings.channels as usize {
            return Err(Failed(format!("{} samples instead of 20 ms", samples.len())));
        }
        self.clean.clear();
        let clean = |value: &f32| if value.is_finite() { value.clamp(-1.0, 1.0) } else { 0.0 };
        self.clean.extend(samples.iter().map(clean));
        let mut packet = [0; 1500];
        let length = self.encoder.encode(&self.clean, PACKET, &mut packet)?;
        // Smaller ones only say that there is nothing to say.
        Ok((length > 2).then(|| Bytes::copy_from_slice(&packet[..length])))
    }

    fn set(&mut self, settings: &AudioSettings) -> Result<(), Failed> {
        let kind = |settings: &AudioSettings| (settings.channels, settings.speech);
        if kind(settings) != kind(&self.settings) {
            *self = Self::new(settings)?;
        } else {
            self.settings = *settings;
            self.apply();
        }
        Ok(())
    }
}

pub struct Decoder {
    decoder: OpusDecoder,
    channels: usize,
    /// How much louder the file wants it.
    gain: f32,
}

impl Decoder {
    pub fn new(track: &Track) -> Result<Self, Failed> {
        let head = &track.config[..];
        let mut channels = track.channels as usize;
        let mut gain = 1.0;
        if let Some(head) = head.strip_prefix(b"OpusHead")
            && let [_, count, _, _, _, _, _, _, low, high, family, ..] = *head
        {
            if family != 0 && count > 2 {
                return Err(Failed("Opus with more than two channels".into()));
            }
            channels = count.into();
            gain = 10f32.powf(f32::from(i16::from_le_bytes([low, high])) / (20.0 * 256.0));
        }
        let channels = channels.clamp(1, 2);
        Ok(Self { decoder: OpusDecoder::new(RATE as i32, channels)?, channels, gain })
    }

    fn run(
        &mut self,
        longest: usize,
        out: &mut Sound,
        run: impl FnOnce(&mut OpusDecoder, &mut [f32]) -> opus_pure::Result<usize>,
    ) -> Result<(), Failed> {
        out.rate = RATE;
        out.channels = self.channels as u32;
        let before = out.samples.len();
        out.samples.resize(before + longest * self.channels, 0.0);
        let result = run(&mut self.decoder, &mut out.samples[before..]);
        let count = *result.as_ref().unwrap_or(&0);
        out.samples.truncate(before + count * self.channels);
        for value in &mut out.samples[before..] {
            // Damaged packets give values in the millions.
            *value = (*value * self.gain).clamp(-1.0, 1.0);
        }
        result?;
        Ok(())
    }
}

impl AudioDecoder for Decoder {
    fn decode(&mut self, sample: &Sample, out: &mut Sound) -> Result<(), Failed> {
        out.samples.clear();
        // An empty one would count as a gap.
        if sample.data.is_empty() || sample.data.len() > MOST_DATA {
            return Err(Failed("not an Opus packet".into()));
        }
        self.run(LONGEST, out, |decoder, out| decoder.decode(&sample.data, LONGEST, out))
    }

    fn conceal(
        &mut self,
        missing: Micros,
        next: Option<&Bytes>,
        out: &mut Sound,
    ) -> Result<(), Failed> {
        out.samples.clear();
        let missing = missing.clamp(0, SECOND) as usize * RATE as usize / SECOND as usize;
        let missing = (missing.min(LONGEST) / SHORTEST).max(1) * SHORTEST;
        let next = next.filter(|next| !next.is_empty() && next.len() <= MOST_DATA);
        if let Some(next) = next
            && self.run(missing, out, |decoder, out| decoder.decode_fec(next, missing, out)).is_ok()
        {
            return Ok(());
        }
        out.samples.clear();
        self.run(missing, out, |decoder, out| decoder.decode(&[], missing, out))
    }

    fn flush(&mut self) {
        let _ = self.decoder.reset_state();
    }
}
