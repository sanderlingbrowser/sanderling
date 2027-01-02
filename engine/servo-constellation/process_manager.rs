/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::process::Child;

use crossbeam_channel::{Receiver, Select};
use log::{debug, warn};
use profile_traits::mem::{ProfilerChan, ProfilerMsg};
use servo_base::generic_channel::{GenericSender, SendError};
use servo_base::id::ScriptEventLoopId;

pub enum Process {
    Unsandboxed(Child),
    Sandboxed(u32),
    /// Sanderling: this one ends when it is dropped.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    Confined(sanderling_sandbox::Child),
}

impl Process {
    pub(crate) fn pid(&self) -> u32 {
        match self {
            Self::Unsandboxed(child) => child.id(),
            Self::Sandboxed(pid) => *pid,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            Self::Confined(child) => child.id(),
        }
    }

    pub(crate) fn wait(&mut self) {
        match self {
            Self::Unsandboxed(child) => {
                // Sanderling: it has said that it is done, or has crashed. A page that has taken
                // over its process could keep it.
                #[cfg(target_os = "linux")]
                let _ = child.kill();
                let _ = child.wait();
            },
            Self::Sandboxed(_pid) => {
                // TODO: use nix::waitpid() on supported platforms.
                warn!("wait() is not yet implemented for sandboxed processes.");
            },
            // It has said that it is done, or has crashed. A page that has taken over its process
            // could keep it, so there is no waiting.
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            Self::Confined(child) => child.end(),
        }
    }
}

type ProcessReceiver = Receiver<Result<(), SendError>>;

/// Sanderling: while this exists, the process knows that the browser is there.
type BrowserSender = GenericSender<()>;

pub(crate) struct ProcessManager {
    processes: Vec<(
        Process,
        ProcessReceiver,
        Option<ScriptEventLoopId>,
        Option<BrowserSender>,
    )>,
    mem_profiler_chan: ProfilerChan,
}

impl ProcessManager {
    pub fn new(mem_profiler_chan: ProfilerChan) -> Self {
        Self {
            processes: vec![],
            mem_profiler_chan,
        }
    }

    /// Sanderling: `event_loop` is what [`Self::remove`] will return.
    pub fn add(
        &mut self,
        receiver: ProcessReceiver,
        process: Process,
        event_loop: Option<ScriptEventLoopId>,
        browser: Option<BrowserSender>,
    ) {
        debug!("Adding process pid={}", process.pid());
        self.processes.push((process, receiver, event_loop, browser));
    }

    /// Added for Sanderling: the number of each process, and the event loop in it.
    pub(crate) fn numbers(&self) -> impl Iterator<Item = (u32, Option<ScriptEventLoopId>)> {
        (self.processes.iter()).map(|(process, _, event_loop, _)| (process.pid(), *event_loop))
    }

    pub fn register<'a>(&'a self, select: &mut Select<'a>) {
        for (_, receiver, ..) in &self.processes {
            select.recv(receiver);
        }
    }

    pub fn receiver_at(&self, index: usize) -> &ProcessReceiver {
        let (_, receiver, ..) = &self.processes[index];
        receiver
    }

    #[servo_tracing::instrument(skip_all)]
    pub fn remove(&mut self, index: usize) -> Option<ScriptEventLoopId> {
        let (mut process, _, event_loop, _browser) = self.processes.swap_remove(index);
        debug!("Removing process pid={}", process.pid());
        // Unregister this process system memory profiler
        self.mem_profiler_chan
            .send(ProfilerMsg::UnregisterReporter(format!(
                "system-content-{}",
                process.pid()
            )));
        process.wait();
        event_loop
    }
}
