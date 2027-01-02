//! Microphones and speakers through WASAPI.

use std::ptr::null_mut;
use std::sync::mpsc::Receiver;

use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_ContainerId, PKEY_Device_FriendlyName,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{
    AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION, AUDIO_EFFECT_TYPE_AUTOMATIC_GAIN_CONTROL,
    AUDIO_EFFECT_TYPE_DEEP_NOISE_SUPPRESSION, AUDIO_EFFECT_TYPE_NOISE_SUPPRESSION,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{HSTRING, PCWSTR, PWSTR, Result};

use super::{Ready, Worker, problem};
use crate::sound::{Blocks, RATE};
use crate::{Device, Effects, Kind, OnEnd, Problem, Running};

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: no preconditions.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// Safety: `text` must be a string that Windows has made for the caller.
unsafe fn take(text: PWSTR) -> String {
    // SAFETY: see above.
    unsafe {
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

pub fn devices() -> Vec<Device> {
    let find = |kind, flow| find(kind, flow).unwrap_or_default();
    let mut devices = find(Kind::Microphone, eCapture);
    devices.extend(find(Kind::Speaker, eRender));
    devices
}

fn find(kind: Kind, flow: EDataFlow) -> Result<Vec<Device>> {
    let mut devices = Vec::new();
    // SAFETY: only calls of objects that are there, and strings that belong to us.
    unsafe {
        let all = enumerator()?;
        // That for calls, if the user has picked another for them.
        let default = all.GetDefaultAudioEndpoint(flow, eCommunications);
        let default = default.and_then(|device| device.GetId()).map(|id| take(id));
        let default = default.unwrap_or_default();
        let list = all.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        for at in 0..list.GetCount()? {
            let device = list.Item(at)?;
            let id = take(device.GetId()?);
            let Ok(about) = device.OpenPropertyStore(STGM_READ) else {
                continue;
            };
            let label = about.GetValue(&PKEY_Device_FriendlyName);
            let group = about.GetValue(&PKEY_Device_ContainerId);
            devices.push(Device {
                is_default: id == default,
                id,
                kind,
                label: label.map(|label| label.to_string()).unwrap_or_default(),
                // As cameras.rs writes it.
                group: group
                    .map(|group| group.to_string().trim_matches(['{', '}']).to_uppercase())
                    .unwrap_or_default(),
            });
        }
    }
    Ok(devices)
}

pub fn open(
    id: Option<&str>,
    effects: Effects,
    start: impl FnOnce(u16, Effects) -> Blocks,
    on_end: OnEnd,
) -> std::result::Result<Running, Problem> {
    let id = id.map(str::to_owned);
    // The blocks are made here, once the thread knows what is left for them to do.
    let (send_blocks, blocks) = std::sync::mpsc::sync_channel(1);
    let ((channels, left), worker) = Worker::<()>::start(
        "Microphone",
        move |ready: Ready<_>, _, receiver| match Stream::open(id.as_deref(), effects) {
            Ok(stream) => {
                let _ = ready.send(Ok((stream.channels, stream.left)));
                if let Ok(blocks) = blocks.recv() {
                    stream.run(&receiver, blocks, on_end);
                }
            }
            Err(problem) => drop(ready.send(Err(problem))),
        },
    )?;
    let _ = send_blocks.send(start(channels, left));
    Ok(Box::new(worker))
}

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: it is ours.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Stream {
    client: IAudioClient2,
    capture: IAudioCaptureClient,
    /// Windows sets it when there is sound.
    event: Event,
    channels: u16,
    /// What Windows does not do.
    left: Effects,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: no preconditions.
        let _ = unsafe { self.client.Stop() };
    }
}

impl Stream {
    fn open(id: Option<&str>, effects: Effects) -> std::result::Result<Self, Problem> {
        let microphones = find(Kind::Microphone, eCapture).map_err(problem)?;
        let found = match id {
            // An id could also be that of a speaker, which would let a page hear what it plays.
            Some(id) => microphones.iter().find(|device| device.id == id),
            None => microphones
                .iter()
                .find(|device| device.is_default)
                .or(microphones.first()),
        };
        Self::start(&found.ok_or(Problem::NotFound)?.id, effects).map_err(problem)
    }

    fn start(id: &str, effects: Effects) -> Result<Self> {
        // SAFETY: only calls of objects that are there. The format says what `run` reads.
        unsafe {
            let device = enumerator()?.GetDevice(&HSTRING::from(id))?;
            let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None)?;
            let wish = |category, options| AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                bIsOffload: false.into(),
                eCategory: category,
                Options: options,
            };
            if effects.echo_cancellation {
                // For these, Windows and drivers take out echo, and noise too.
                let calls = wish(AudioCategory_Communications, AUDCLNT_STREAMOPTIONS_NONE);
                client.SetClientProperties(&calls)?;
            } else {
                // As it comes from the microphone. Not every driver can do that.
                let raw = wish(AudioCategory_Other, AUDCLNT_STREAMOPTIONS_RAW);
                let _ = client.SetClientProperties(&raw);
            }
            let mix = client.GetMixFormat()?;
            let most = (*mix).nChannels;
            CoTaskMemFree(Some(mix.cast()));
            // Voices are in the middle, and cleaning them takes half as long like this.
            let channels = if effects == Effects::NONE {
                most.clamp(1, 2)
            } else {
                1
            };
            let format = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: channels,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * u32::from(channels) * 4,
                nBlockAlign: channels * 4,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                // 100 ms, in case the computer is busy.
                1_000_000,
                0,
                &format,
                None,
            )?;
            let event = Event(CreateEventW(None, false, false, PCWSTR::null())?);
            client.SetEventHandle(event.0)?;
            let left = if effects.echo_cancellation {
                left(&client, effects)
            } else {
                effects
            };
            let stream = Self {
                capture: client.GetService()?,
                client,
                event,
                channels,
                left,
            };
            stream.client.Start()?;
            Ok(stream)
        }
    }

    fn run(self, receiver: &Receiver<Option<()>>, mut blocks: Blocks, on_end: OnEnd) {
        while receiver.try_recv().is_err() {
            // It comes every 10 ms, or not at all if the device is gone.
            // SAFETY: the event exists.
            unsafe { WaitForSingleObject(self.event.0, 100) };
            if let Err(error) = self.read(&mut blocks) {
                drop(self);
                return on_end(problem(error));
            }
        }
    }

    fn read(&self, blocks: &mut Blocks) -> Result<()> {
        // SAFETY: the frames are there until `ReleaseBuffer`, in the format that was asked for.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let count = frames as usize * usize::from(self.channels);
                let is_silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                if is_silent || data.is_null() {
                    blocks.push(&vec![0.0; count]);
                } else {
                    blocks.push(std::slice::from_raw_parts(data.cast::<f32>(), count));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

/// Turns off what is not wanted, and says what is wanted but not done. Before Windows 11 it does
/// not tell. Then all is done here: doing it twice is better than not at all.
fn left(client: &IAudioClient2, effects: Effects) -> Effects {
    let mut left = effects;
    // SAFETY: the list has as many as is said, and is freed.
    unsafe {
        let Ok(manager) = client.GetService::<IAudioEffectsManager>() else {
            return left;
        };
        let (mut list, mut count) = (null_mut(), 0);
        if manager.GetAudioEffects(&mut list, &mut count).is_err() || list.is_null() {
            return left;
        }
        for effect in std::slice::from_raw_parts(list, count as usize) {
            let wanted = match effect.id {
                AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION => &mut left.echo_cancellation,
                AUDIO_EFFECT_TYPE_NOISE_SUPPRESSION | AUDIO_EFFECT_TYPE_DEEP_NOISE_SUPPRESSION => {
                    &mut left.noise_suppression
                }
                AUDIO_EFFECT_TYPE_AUTOMATIC_GAIN_CONTROL => &mut left.auto_gain,
                _ => continue,
            };
            let is_wanted = match effect.id {
                AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION => effects.echo_cancellation,
                AUDIO_EFFECT_TYPE_AUTOMATIC_GAIN_CONTROL => effects.auto_gain,
                _ => effects.noise_suppression,
            };
            let mut is_on = effect.state == AUDIO_EFFECT_STATE_ON;
            if is_on != is_wanted && effect.canSetState.as_bool() {
                let state = if is_wanted {
                    AUDIO_EFFECT_STATE_ON
                } else {
                    AUDIO_EFFECT_STATE_OFF
                };
                if manager.SetAudioEffectState(effect.id, state).is_ok() {
                    is_on = is_wanted;
                }
            }
            if is_on {
                *wanted = false;
            }
        }
        CoTaskMemFree(Some(list.cast()));
    }
    left
}
