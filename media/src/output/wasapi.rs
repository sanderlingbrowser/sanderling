//! Sound through the default device of Windows, or one that is chosen.

use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::core::{HSTRING, Result};

use super::{BUFFER, Lost, Output};
use crate::decode::use_com;

pub struct Device {
    devices: IMMDeviceEnumerator,
    /// To see when the user picks another device. None if it is not the default one that is wanted.
    id: Option<Vec<u16>>,
    checked: Instant,
    client: IAudioClient,
    render: IAudioRenderClient,
    size: u32,
    rate: u32,
    latency: Duration,
}

fn default_device(devices: &IMMDeviceEnumerator) -> Result<(IMMDevice, Vec<u16>)> {
    // SAFETY: the id is a string that has to be freed.
    unsafe {
        let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let id = device.GetId()?;
        let copy = id.as_wide().to_vec();
        CoTaskMemFree(Some(id.0.cast()));
        Ok((device, copy))
    }
}

pub fn open(rate: u32, device: Option<&str>) -> Option<Device> {
    use_com();
    try_open(rate, device).ok()
}

fn try_open(rate: u32, wanted: Option<&str>) -> Result<Device> {
    // SAFETY: the format says what `write` writes.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let (device, id) = match wanted {
            Some(wanted) => (devices.GetDevice(&HSTRING::from(wanted))?, None),
            None => {
                let (device, id) = default_device(&devices)?;
                (device, Some(id))
            },
        };
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: 2,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER.as_nanos() as i64 / 100,
            0,
            &format,
            None,
        )?;
        Ok(Device {
            id,
            checked: Instant::now(),
            size: client.GetBufferSize()?,
            render: client.GetService()?,
            latency: Duration::from_nanos(client.GetStreamLatency().unwrap_or(0).max(0) as u64 * 100),
            rate,
            client,
            devices,
        })
    }
}

impl Device {
    fn waiting(&self) -> Result<u32> {
        // SAFETY: no preconditions.
        unsafe { self.client.GetCurrentPadding() }
    }
}

impl Output for Device {
    fn room(&mut self) -> std::result::Result<usize, Lost> {
        if self.checked.elapsed() > Duration::from_secs(1) {
            self.checked = Instant::now();
            if let Some(own) = &self.id
                && default_device(&self.devices).is_ok_and(|(_, id)| id != *own)
            {
                return Err(Lost);
            }
        }
        let waiting = self.waiting().map_err(|_| Lost)?;
        Ok(self.size.saturating_sub(waiting) as usize)
    }

    fn write(&mut self, frames: &[[f32; 2]]) -> std::result::Result<(), Lost> {
        // SAFETY: Windows gives room for as many frames as asked for, or an error.
        unsafe {
            let room = self.render.GetBuffer(frames.len() as u32).map_err(|_| Lost)?;
            std::ptr::copy_nonoverlapping(frames.as_ptr().cast(), room, size_of_val(frames));
            self.render.ReleaseBuffer(frames.len() as u32, 0).map_err(|_| Lost)
        }
    }

    fn delay(&mut self) -> Duration {
        let waiting = self.waiting().unwrap_or(0);
        Duration::from_secs_f64(f64::from(waiting) / f64::from(self.rate)) + self.latency
    }

    fn start(&mut self) {
        // SAFETY: no preconditions, here and below. A device that is gone shows in `room`.
        let _ = unsafe { self.client.Start() };
    }

    fn stop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }

    fn clear(&mut self) {
        // Only works while it is stopped.
        let _ = unsafe { self.client.Reset() };
    }
}
