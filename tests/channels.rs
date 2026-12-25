//! Checks that a channel which was sent through another one closes on Windows. Each request that
//! sends something to a server needs such a channel, and a page can make thousands of them.

#![cfg(windows)]

use ipc_channel::ipc::{self, IpcSender};
use ipc_channel::{IpcError, TryRecvError};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

fn open_handles() -> u32 {
    let mut count = 0;
    // SAFETY: `count` is valid for the length of the call.
    let done = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    assert_ne!(done, 0);
    count
}

fn send_a_channel() {
    let (sender, receiver) = ipc::channel::<IpcSender<u32>>().unwrap();
    let (inner_sender, inner_receiver) = ipc::channel::<u32>().unwrap();
    sender.send(inner_sender).unwrap();
    let inner_sender = receiver.recv().unwrap();
    inner_sender.send(7).unwrap();
    assert_eq!(inner_receiver.recv().unwrap(), 7);
    drop(inner_sender);
    // As published, this would wait for ever, so ask instead of waiting.
    let closed = inner_receiver.try_recv_timeout(std::time::Duration::from_secs(5));
    assert!(matches!(
        closed,
        Err(TryRecvError::IpcError(IpcError::Disconnected))
    ));
}

#[test]
fn channels_that_were_sent_are_closed() {
    send_a_channel();
    let before = open_handles();
    for _ in 0..200 {
        send_a_channel();
    }
    let after = open_handles();
    assert!(after < before + 50, "{before} handles, then {after}");
}
