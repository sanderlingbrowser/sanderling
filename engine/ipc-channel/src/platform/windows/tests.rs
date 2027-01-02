use std::thread;
use std::time::Duration;

use super::exchange::{deposit, redeem};
use super::{channel, dup_handle, Attachments, OsIpcChannel, OutOfBandMessage, WinIpcError};
use crate::platform::OsIpcSharedMemory;

/// A message with shared memory that claims to have `size` bytes.
fn redeem_shmem(shmem: &OsIpcSharedMemory, size: u64) -> Result<Attachments, WinIpcError> {
    OutOfBandMessage {
        ticket: deposit(vec![dup_handle(&shmem.handle).unwrap()]).unwrap(),
        shmem_sizes: vec![size],
        ..OutOfBandMessage::default()
    }
    .redeem()
}

#[test]
fn handles_can_be_redeemed_once() {
    let shmem = OsIpcSharedMemory::from_bytes(b"hello");
    let ticket = deposit(vec![dup_handle(&shmem.handle).unwrap()]).unwrap();
    let (handles, from_content) = redeem(ticket).unwrap();
    assert!(handles[0] == shmem.handle);
    assert!(!from_content);
    assert!(redeem(ticket).is_err());
}

#[test]
fn shared_memory_is_not_larger_than_it_is() {
    let shmem = OsIpcSharedMemory::from_byte(7, 5000);
    assert_eq!(redeem_shmem(&shmem, 5000).unwrap().shmems[0][..], [7; 5000]);
    for size in [2 * 4096 + 1, 1 << 40, u64::MAX] {
        assert!(redeem_shmem(&shmem, size).is_err());
    }
}

#[test]
fn files_can_be_shared_for_reading() {
    let path = std::env::temp_dir().join(format!("ipc-channel-{}", std::process::id()));
    std::fs::write(&path, b"hello").unwrap();
    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: nobody else knows the file.
    let shmem = unsafe { OsIpcSharedMemory::from_file(&file) }.unwrap();
    let received = redeem_shmem(&shmem, 5).unwrap();
    assert_eq!(received.shmems[0][..], *b"hello");
    drop((shmem, received, file));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_message_has_the_handles_it_says() {
    let shmem = OsIpcSharedMemory::from_bytes(b"hello");
    let handle = || dup_handle(&shmem.handle).unwrap();
    for (channels, shmems) in [(0, 0), (0, 2), (1, 1), (u32::MAX, 1)] {
        let message = OutOfBandMessage {
            ticket: deposit(vec![handle()]).unwrap(),
            channels,
            shmem_sizes: vec![5; shmems],
            big_data_size: None,
        };
        assert!(message.redeem().is_err(), "{channels} {shmems}");
    }
}

fn redeem_channel(handle: super::WinHandle) -> Result<Attachments, WinIpcError> {
    OutOfBandMessage {
        ticket: deposit(vec![handle]).unwrap(),
        channels: 1,
        ..OutOfBandMessage::default()
    }
    .redeem()
}

/// Pictures of the graphics card travel like this.
#[test]
fn something_of_the_system_arrives_but_is_no_channel() {
    let shmem = OsIpcSharedMemory::from_bytes(b"hello");
    let arrived = || {
        let handle = dup_handle(&shmem.handle).unwrap();
        redeem_channel(handle).unwrap().channels.remove(0)
    };
    let owned = arrived().to_sender().to_owned_handle().unwrap();
    let handle = std::os::windows::io::IntoRawHandle::into_raw_handle(owned);
    assert!(super::WinHandle::new(super::HANDLE(handle)) == shmem.handle);
    assert!(arrived().to_sender().send(b"hello", vec![], vec![]).is_err());
    assert!(arrived().to_receiver().recv().is_err());
    // Neither is a channel something of the system.
    let (sender, _receiver) = channel().unwrap();
    let mut sender = redeem_channel(sender.handle).unwrap().channels.remove(0);
    assert!(sender.to_sender().to_owned_handle().is_none());
}

#[test]
fn files_do_not_arrive_as_channels() {
    let path = std::env::temp_dir().join(format!("ipc-channel-{}-file", std::process::id()));
    std::fs::write(&path, b"hello").unwrap();
    let file = std::os::windows::io::IntoRawHandle::into_raw_handle(
        std::fs::File::options().write(true).open(&path).unwrap(),
    );
    assert!(redeem_channel(super::WinHandle::new(super::HANDLE(file))).is_err());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_bad_message_does_not_end_a_channel() {
    let (sender, receiver) = channel().unwrap();
    let mut set = super::OsIpcReceiverSet::new().unwrap();
    set.add(receiver).unwrap();
    // Four bytes that are no attachments.
    let mut bad = [0u32.to_le_bytes(), 4u32.to_le_bytes()].concat();
    bad.extend_from_slice(&[0xff; 4]);
    super::write_buf(&sender.handle, &bad).unwrap();
    sender.send(b"good", vec![], vec![]).unwrap();
    let mut results = set.select().unwrap().into_iter();
    let (_, message) = results.next().unwrap().unwrap();
    assert_eq!(message.data, b"good");
}

#[test]
fn messages_of_all_sizes_arrive() {
    let (sender, receiver) = channel().unwrap();
    let sizes = [0, 1, 65_536, 69_000, 69_623, 69_624, 69_625, 70_000, 20_000_000];
    let thread = thread::spawn(move || {
        for (index, size) in sizes.into_iter().enumerate() {
            let (extra, _receiver) = channel().unwrap();
            sender
                .send(
                    &vec![index as u8; size],
                    vec![OsIpcChannel::Sender(extra)],
                    vec![OsIpcSharedMemory::from_bytes(b"hello")],
                )
                .unwrap();
        }
    });
    for (index, size) in sizes.into_iter().enumerate() {
        let mut message = receiver.recv().unwrap();
        assert!(message.data == vec![index as u8; size]);
        assert_eq!(message.os_ipc_channels.len(), 1);
        drop(message.os_ipc_channels[0].to_sender());
        assert_eq!(message.os_ipc_shared_memory_regions[0][..], *b"hello");
    }
    thread.join().unwrap();
}

/// A set can go while something has arrived that nobody has asked for yet.
#[test]
fn set_with_unread_messages_can_be_dropped() {
    for _ in 0..50 {
        let mut set = super::OsIpcReceiverSet::new().unwrap();
        let senders: Vec<_> = (0..20)
            .map(|_| {
                let (sender, receiver) = channel().unwrap();
                set.add(receiver).unwrap();
                sender
            })
            .collect();
        for (index, sender) in senders.into_iter().enumerate() {
            match index % 3 {
                0 => sender.send(b"unread", vec![], vec![]).unwrap(),
                1 => drop(sender),
                // Nothing arrives here before the set is gone.
                _ => std::mem::forget(sender),
            }
        }
        drop(set);
    }
}

/// A channel whose only sender is in the message that the test gives to `send`. What it returns
/// tells whether that sender has gone with it.
fn is_closed_after(send: impl FnOnce(OsIpcChannel)) -> bool {
    let (sender, receiver) = channel().unwrap();
    send(OsIpcChannel::Sender(sender));
    matches!(
        receiver.try_recv_timeout(Duration::from_secs(1)),
        Err(WinIpcError::ChannelClosed)
    )
}

#[test]
fn what_could_not_be_sent_is_closed() {
    let (sender, receiver) = channel().unwrap();
    drop(receiver);
    assert!(is_closed_after(|channel| {
        assert!(sender.send(b"late", vec![channel], vec![]).is_err());
    }));
}

#[test]
fn what_nobody_has_read_is_closed() {
    for size in [0, 5, 20_000, 100_000] {
        let (sender, receiver) = channel().unwrap();
        sender.send(b"first", vec![], vec![]).unwrap();
        assert!(is_closed_after(|channel| {
            sender.send(&vec![1; size], vec![channel], vec![]).unwrap();
            drop(receiver);
        }));
    }
}

/// The first message is read, and what follows has come with it or is still in the pipe.
#[test]
fn what_nobody_has_read_after_another_message_is_closed() {
    let (sender, receiver) = channel().unwrap();
    assert!(is_closed_after(|channel| {
        sender.send(b"first", vec![], vec![]).unwrap();
        sender.send(b"second", vec![channel], vec![]).unwrap();
        assert_eq!(receiver.recv().unwrap().data, b"first");
        drop(receiver);
    }));
}

#[test]
fn what_nobody_has_read_in_a_set_is_closed() {
    let (sender, receiver) = channel().unwrap();
    let mut set = super::OsIpcReceiverSet::new().unwrap();
    set.add(receiver).unwrap();
    // The read that the set has begun takes this one.
    sender.send(b"first", vec![], vec![]).unwrap();
    assert!(is_closed_after(|channel| {
        sender.send(b"last", vec![channel], vec![]).unwrap();
        drop(set);
    }));
}

#[test]
fn reading_an_empty_pipe_does_not_wait() {
    let (_sender, receiver) = channel().unwrap();
    let reader = receiver.reader.borrow();
    let mut buffer = b"before".to_vec();
    assert!(super::read_without_waiting(&reader.handle, &mut buffer, 100).is_err());
    assert_eq!(buffer, b"before");
}

/// A page's process may have kept the end of the pipe that it gave away.
#[test]
fn a_reader_goes_away_while_another_empties_the_pipe() {
    for _ in 0..200 {
        let (sender, receiver) = channel().unwrap();
        for _ in 0..50 {
            sender.send(b"", vec![], vec![]).unwrap();
        }
        let copy = super::dup_handle(&receiver.reader.borrow().handle).unwrap();
        let thief = thread::spawn(move || {
            let mut buffer = Vec::new();
            while super::read_without_waiting(&copy, &mut buffer, 8).is_ok() {}
        });
        let (done, is_done) = std::sync::mpsc::channel();
        thread::spawn(move || {
            drop(receiver);
            done.send(()).unwrap();
        });
        is_done
            .recv_timeout(Duration::from_secs(10))
            .expect("the reader waits");
        thief.join().unwrap();
        drop(sender);
    }
}

/// More than one look at the pipe takes in.
#[test]
fn what_nobody_has_read_after_many_messages_is_closed() {
    let (sender, receiver) = channel().unwrap();
    for _ in 0..1000 {
        sender.send(b"", vec![], vec![]).unwrap();
    }
    assert!(is_closed_after(|channel| {
        sender.send(b"last", vec![channel], vec![]).unwrap();
        drop(receiver);
    }));
}

#[test]
fn who_else_has_it() {
    let (sender, receiver) = channel().unwrap();
    let memory = OsIpcSharedMemory::from_bytes(&[7; 5000]);
    assert!(memory.is_only_one());
    sender.send(&[1], vec![], vec![memory.clone()]).unwrap();
    // It is on its way, then with the receiver, and then nowhere else.
    assert!(!memory.is_only_one());
    let message = receiver.recv().unwrap();
    assert!(!memory.is_only_one());
    drop(message);
    assert!(memory.is_only_one());
}

#[test]
fn a_message_cannot_be_larger_than_any_that_is_sent() {
    let (sender, receiver) = channel().unwrap();
    let flood = thread::spawn(move || {
        for _ in 0..256 {
            super::write_buf(&sender.handle, &[0xff; 64 * 1024]).unwrap();
        }
    });
    loop {
        let result = receiver.recv();
        assert!(receiver.reader.borrow().read_buf.capacity() <= 4 * super::PIPE_BUFFER_SIZE);
        match result {
            Err(WinIpcError::BadMessage) => {},
            Err(WinIpcError::ChannelClosed) => break,
            _ => panic!("this is no message"),
        }
    }
    flood.join().unwrap();
}

#[test]
fn the_channel_goes_on_after_a_message_that_is_too_large() {
    let (sender, receiver) = channel().unwrap();
    super::write_buf(&sender.handle, &[0xff; 100]).unwrap();
    assert!(matches!(receiver.recv(), Err(WinIpcError::BadMessage)));
    // As large as they get without shared memory, and with it.
    for size in [super::PIPE_BUFFER_SIZE - 9, super::PIPE_BUFFER_SIZE, 1_000_000] {
        let data = vec![7; size];
        thread::scope(|scope| {
            scope.spawn(|| sender.send(&data, vec![], vec![]).unwrap());
            assert!(receiver.recv().unwrap().data == data);
        });
    }
}

/// The handles of a message do not count for its limit, as there is room for them beside the data.
#[test]
fn thousands_of_handles_go_with_a_message() {
    let (sender, receiver) = channel().unwrap();
    for (regions, channels) in [(2000, 0), (0, 2000), (2000, 2000), (4096, 0)] {
        for size in [10, super::PIPE_BUFFER_SIZE - 9, 1_000_000] {
            let data = vec![7; size];
            // As large as a picture with 100 by 100 pixels. All are the same, to save memory.
            let memory = OsIpcSharedMemory::from_bytes(&[3; 40_000]);
            let (port, _keep) = channel().unwrap();
            let ports = (0..channels)
                .map(|_| OsIpcChannel::Sender(port.clone()))
                .collect();
            let memories = vec![memory; regions];
            let mut message = thread::scope(|scope| {
                scope.spawn(|| sender.send(&data, ports, memories).unwrap());
                receiver.recv().unwrap()
            });
            assert!(message.data == data);
            assert_eq!(message.os_ipc_channels.len(), channels);
            // They must not go away unused.
            message.os_ipc_channels.iter_mut().for_each(|port| drop(port.to_sender()));
            assert_eq!(message.os_ipc_shared_memory_regions.len(), regions);
            assert_eq!(message.os_ipc_shared_memory_regions.last().map_or(3, |last| last[39_999]), 3);
        }
    }
}
