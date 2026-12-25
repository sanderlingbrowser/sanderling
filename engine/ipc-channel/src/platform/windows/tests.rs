use std::thread;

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
    for (channels, shmems) in [(0, 0), (0, 2), (1, 1), (u32::MAX, 1), (1, 0)] {
        let message = OutOfBandMessage {
            ticket: deposit(vec![handle()]).unwrap(),
            channels,
            shmem_sizes: vec![5; shmems],
            big_data_size: None,
        };
        assert!(message.redeem().is_err(), "{channels} {shmems}");
    }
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
