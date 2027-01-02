/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: asks the devices what the graphics card has finished, as long as there is something
//! to wait for. Rewritten: waiting inside of wgpu keeps everybody else from destroying textures, and
//! each canvas does that after each frame.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use log::warn;
use wgpu_core::device::Device;
use wgpu_types::{PollStatus, PollType};

/// How long a finished picture can wait to be noticed.
const PAUSE: Duration = Duration::from_micros(300);

#[derive(Default)]
struct Shared {
    /// The number of closures that wgpu still has to call.
    waiting: AtomicUsize,
    is_done: AtomicBool,
    devices: Mutex<Vec<Weak<Device>>>,
}

impl Shared {
    /// Returns whether there is more to wait for.
    fn poll(&self) -> bool {
        let devices: Vec<_> = {
            let mut devices = self.devices.lock().unwrap_or_else(PoisonError::into_inner);
            devices.retain(|device| device.strong_count() > 0);
            devices.iter().filter_map(Weak::upgrade).collect()
        };
        let mut is_busy = false;
        for device in devices {
            match device.poll(PollType::Poll) {
                Ok(PollStatus::QueueEmpty) => {},
                Ok(_) => is_busy = true,
                Err(error) => warn!("Could not ask a device for finished work: {error}"),
            }
        }
        is_busy || self.waiting.load(Ordering::Acquire) != 0
    }
}

pub(crate) struct Poller {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Poller {
    pub(crate) fn new() -> Self {
        let shared = Arc::new(Shared::default());
        let there = shared.clone();
        let thread = thread::Builder::new()
            .name("WGPU poller".into())
            .spawn(move || {
                while !there.is_done.load(Ordering::Acquire) {
                    if there.poll() {
                        thread::sleep(PAUSE);
                    } else {
                        thread::park();
                    }
                }
            })
            .expect("Spawning thread should not fail");
        Self { shared, thread: Some(thread) }
    }

    pub(crate) fn add(&self, device: &Arc<Device>) {
        let mut devices = self.shared.devices.lock().unwrap_or_else(PoisonError::into_inner);
        devices.push(Arc::downgrade(device));
    }

    /// Keeps the thread awake until the result is dropped.
    pub(crate) fn token(&self) -> WorkToken {
        self.shared.waiting.fetch_add(1, Ordering::AcqRel);
        WorkToken(self.shared.clone())
    }

    /// There may be something to wait for now.
    pub(crate) fn wake(&self) {
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        self.shared.is_done.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// Somebody waits for a closure that wgpu has to call.
pub(crate) struct WorkToken(Arc<Shared>);

impl Drop for WorkToken {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::AcqRel);
    }
}
