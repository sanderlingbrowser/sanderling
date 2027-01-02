/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::process::Child;
use std::time::{Duration, Instant};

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

/// Sanderling: how long a process may take to end once nothing needs it. Pages save and free what
/// they have in that time. One with a script that never ends would take for ever.
const TIME_TO_END: Duration = Duration::from_secs(5);

pub(crate) struct ProcessManager {
    processes: Vec<(
        Process,
        ProcessReceiver,
        Option<ScriptEventLoopId>,
        Option<BrowserSender>,
    )>,
    /// Sanderling: since when nothing needs these.
    unneeded: Vec<(ScriptEventLoopId, Instant)>,
    mem_profiler_chan: ProfilerChan,
}

impl ProcessManager {
    pub fn new(mem_profiler_chan: ProfilerChan) -> Self {
        Self {
            processes: vec![],
            unneeded: vec![],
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
        self.unneeded.retain(|(id, _)| Some(*id) != event_loop);
        event_loop
    }

    /// Sanderling: the processes of pages that had their time to end and are still there, and when
    /// to ask again.
    pub(crate) fn overdue(
        &mut self,
        now: Instant,
        is_needed: impl Fn(ScriptEventLoopId) -> bool,
    ) -> (Vec<ScriptEventLoopId>, Option<Instant>) {
        let all = self.processes.iter().filter_map(|(_, _, event_loop, _)| *event_loop);
        self.unneeded = all
            .filter(|id| !is_needed(*id))
            .map(|id| {
                let known = self.unneeded.iter().find(|(known, _)| *known == id);
                (id, known.map_or(now, |(_, since)| *since))
            })
            .collect();
        let (late, waiting): (Vec<_>, Vec<_>) =
            self.unneeded.iter().partition(|(_, since)| *since + TIME_TO_END <= now);
        let next = waiting.iter().map(|(_, since)| *since + TIME_TO_END).min();
        (late.into_iter().map(|(id, _)| id).collect(), next)
    }

    /// Sanderling: for [`Self::remove`].
    pub(crate) fn index_of(&self, event_loop: ScriptEventLoopId) -> Option<usize> {
        (self.processes.iter()).position(|(_, _, id, _)| *id == Some(event_loop))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use servo_base::generic_channel;

    use super::*;

    #[test]
    fn processes_get_their_time_to_end() {
        let (profiler, _messages) = generic_channel::channel().unwrap();
        let mut manager = ProcessManager::new(ProfilerChan(profiler));
        let [stuck, used] = [0, 1].map(|_| {
            let id = ScriptEventLoopId::new();
            let child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
            let (_sender, receiver) = generic_channel::channel().unwrap();
            let receiver = receiver.route_preserving_errors();
            manager.add(receiver, Process::Unsandboxed(child), Some(id), None);
            id
        });
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let (late, next) = manager.overdue(start, |id| id == used);
        assert_eq!((late, next), (vec![], Some(start + TIME_TO_END)));
        // A new page has come, so the time starts again after it.
        assert_eq!(manager.overdue(start + second, |_| true), (vec![], None));
        let (late, next) = manager.overdue(start + TIME_TO_END, |id| id == used);
        assert_eq!((late, next), (vec![], Some(start + TIME_TO_END * 2)));
        let (late, next) = manager.overdue(start + TIME_TO_END * 2, |id| id == used);
        assert_eq!((late, next), (vec![stuck], None));
        for id in [stuck, used] {
            let index = manager.index_of(id).unwrap();
            assert_eq!(manager.remove(index), Some(id));
        }
        assert!(manager.processes.is_empty() && manager.unneeded.is_empty());
    }
}
