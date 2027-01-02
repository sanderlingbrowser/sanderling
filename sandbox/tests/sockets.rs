//! The process that reads what servers send gets open connections and can use them, but cannot
//! connect to anything itself.

#![cfg(windows)]

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;
use std::{env, fs, thread};

use sanderling_sandbox::{Policy, give_socket, spawn, take_socket};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PIPE: &str = "SANDERLING_TEST_PIPE";
const PORT: &str = "SANDERLING_TEST_PORT";

/// Does nothing unless the other test has started it.
#[test]
fn inside() {
    let (Ok(pipe), Ok(port)) = (env::var(PIPE), env::var(PORT)) else {
        return;
    };
    use std::io::Read;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};

    // SAFETY: the other test has made it for this process.
    let pipe = unsafe { OwnedHandle::from_raw_handle(pipe.parse::<usize>().unwrap() as *mut _) };
    let mut given = Vec::new();
    fs::File::from(pipe).read_to_end(&mut given).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build();
    runtime.unwrap().block_on(async {
        let mut stream = tokio::net::TcpStream::from_std(take_socket(&given).unwrap()).unwrap();
        stream.write_all(b"question").await.unwrap();
        let mut answer = [0; 6];
        stream.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"answer");
        eprintln!("GOT AN ANSWER");
    });
    let limit = Duration::from_secs(5);
    for address in [format!("127.0.0.1:{port}"), "1.1.1.1:80".into()] {
        let address: SocketAddr = address.parse().unwrap();
        let result: io::Result<_> = TcpStream::connect_timeout(&address, limit);
        eprintln!("{} {address}: {result:?}", if result.is_ok() { "ESCAPED" } else { "HELD" });
    }
    let file = fs::read(env::var("SANDERLING_TEST_FILE").unwrap());
    eprintln!("{} a file: {file:?}", if file.is_ok() { "ESCAPED" } else { "HELD" });
    eprintln!("ALL TRIED");
}

#[test]
fn gets_connections_but_makes_none() {
    use std::io::{Read, Write};
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

    if env::var_os(PIPE).is_some() {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut question = [0; 8];
        stream.read_exact(&mut question).unwrap();
        stream.write_all(b"answer").unwrap();
        // Others would be from the inside.
        listener
    });
    let secret = env::temp_dir().join(format!("sanderling-secret-{}", std::process::id()));
    fs::write(&secret, "secret").unwrap();
    let report = env::temp_dir().join(format!("sanderling-sockets-{}", std::process::id()));
    // SAFETY: nothing else runs that reads them.
    unsafe { env::set_var("SANDERLING_PAGE_ERRORS", &report) };
    let (reader, mut writer) = io::pipe().unwrap();
    // SAFETY: the handle is open.
    unsafe {
        SetHandleInformation(reader.as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)
    };
    let child = spawn(
        &env::current_exe().unwrap(),
        &["inside", "--exact", "--test-threads=1", "--nocapture"],
        &[
            (PIPE.into(), (reader.as_raw_handle() as usize).to_string().into()),
            (PORT.into(), port.to_string().into()),
            ("SANDERLING_TEST_FILE".into(), secret.clone().into()),
        ],
        &[reader.as_raw_handle()],
        sanderling_sandbox::error_output(),
        Policy::for_network(),
        |_| Ok(()),
    )
    .unwrap();
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    writer.write_all(&give_socket(stream, child.id()).unwrap()).unwrap();
    drop(writer);
    child.wait().unwrap();
    let text = String::from_utf8_lossy(&fs::read(&report).unwrap()).into_owned();
    println!("{text}");
    let _ = fs::remove_file(&report);
    let _ = fs::remove_file(&secret);
    assert!(text.contains("GOT AN ANSWER") && text.contains("ALL TRIED"));
    assert!(!text.contains("ESCAPED"));
    server.join().unwrap();
}
