//! Open connections on their way to a process that cannot open any itself.

use std::io;
use std::net::{TcpStream, UdpSocket};
use std::os::windows::io::{AsRawSocket, FromRawSocket};

use windows_sys::Win32::Networking::WinSock::{
    FROM_PROTOCOL_INFO, INVALID_SOCKET, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED,
    WSADuplicateSocketW, WSAPROTOCOL_INFOW, WSASocketW,
};

const SIZE: usize = size_of::<WSAPROTOCOL_INFOW>();

/// Gives a connection to another process, which gets it with [`take_socket`]. The result is what that
/// needs, and of no use to any other process.
pub fn give_socket(stream: TcpStream, process: u32) -> io::Result<Vec<u8>> {
    let mut info = WSAPROTOCOL_INFOW::default();
    // SAFETY: the socket is open, and `info` can be written. It is plain numbers without gaps.
    unsafe {
        if WSADuplicateSocketW(stream.as_raw_socket() as usize, process, &mut info) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(std::slice::from_raw_parts((&raw const info).cast::<u8>(), SIZE).to_vec())
    }
}

/// The connection does not make anybody wait.
pub fn take_socket(given: &[u8]) -> io::Result<TcpStream> {
    // The standard library prepares the system's part for sockets with its first one, and it does
    // not matter whether that one can be used.
    drop(UdpSocket::bind("127.0.0.1:0"));
    if given.len() != SIZE {
        return Err(io::Error::other("this is not a socket"));
    }
    let mut info = WSAPROTOCOL_INFOW::default();
    // SAFETY: both have this size, and any numbers will do. The new socket belongs to nobody else.
    let stream = unsafe {
        (&raw mut info)
            .cast::<u8>()
            .copy_from_nonoverlapping(given.as_ptr(), SIZE);
        let socket = WSASocketW(
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            &info,
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        );
        if socket == INVALID_SOCKET {
            return Err(io::Error::last_os_error());
        }
        TcpStream::from_raw_socket(socket as _)
    };
    stream.set_nonblocking(true)?;
    Ok(stream)
}
