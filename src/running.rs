//! One browser for each data folder: when it is started again, as other programs do to open a
//! link, the one that is running opens a tab for it. Two at once would overwrite each other's
//! cookies and settings. Browsers with data folders of their own do not notice each other.
//!
//! The first one holds a lock in the data folder and listens where only the same user can reach it:
//! on a socket in that folder, or on Windows on a pipe whose name is in a file there. The others
//! send it an address, or an empty line for an empty tab.

use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use url::Url;

use crate::browser::Request;

#[cfg(windows)]
use self::pipe as system;
#[cfg(unix)]
use self::socket as system;

const LOCK: &str = "running.lock";
/// The first one may still be starting, or closing.
const LONGEST_WAIT: Duration = Duration::from_secs(5);
const BETWEEN_TRIES: Duration = Duration::from_millis(50);
/// A program that connects and says nothing must not keep the others out.
const PATIENCE: Duration = Duration::from_secs(1);
/// Addresses with data in them can be long.
const LONGEST: u64 = 4 << 20;
/// In place of an address, for a window in front and no new tab. It is no address.
const FRONT: &str = "front";

/// As long as this exists, no other one starts.
pub struct Only {
    lock: File,
    data: PathBuf,
}

/// Becomes the only one with this data folder. Returns None after handing `url` to the one that
/// is running already.
pub fn become_only(data: &Path, url: Option<&Url>) -> Result<Option<Only>, String> {
    let failed = |error| format!("could not use {}: {error}", data.display());
    system::create_folder(data).map_err(failed)?;
    let lock = File::create(data.join(LOCK)).map_err(failed)?;
    let only = |lock| {
        let data = data.to_owned();
        Ok(Some(Only { lock, data }))
    };
    let started = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return only(lock),
            Err(TryLockError::WouldBlock) => {
                if system::hand_over(data, url.map_or("", Url::as_str)).is_ok() {
                    return Ok(None);
                }
            }
            // Some network drives have no locks. One browser at a time works there too.
            Err(TryLockError::Error(_)) => return only(lock),
        }
        if started.elapsed() > LONGEST_WAIT {
            return Err("it is already running, but does not answer".into());
        }
        thread::sleep(BETWEEN_TRIES);
    }
}

/// Makes a folder that only this user can look into.
pub fn create_folder(folder: &Path) -> io::Result<()> {
    system::create_folder(folder)
}

/// Whether a browser runs with this data folder.
pub fn is_running(data: &Path) -> io::Result<bool> {
    let lock = match File::options().write(true).open(data.join(LOCK)) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match lock.try_lock() {
        // It is free again when the file closes.
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Asks the browser with this data folder to come to the front. Returns whether there is one.
pub fn bring_to_front(data: &Path) -> bool {
    // A version from before this opens a tab at least.
    system::hand_over(data, FRONT).is_ok() || system::hand_over(data, "").is_ok()
}

impl Only {
    /// Sends what others ask to open to `requests`, and calls `wake` each time.
    pub fn listen(&self, requests: Sender<Request>, wake: impl Fn() + Clone + Send + 'static) {
        if let Err(error) = system::listen(&self.data, requests, wake) {
            // It still works on its own.
            eprintln!("sanderling: links from other programs will not open: {error}");
        }
    }
}

impl Drop for Only {
    fn drop(&mut self) {
        // In this order, so that it is never that of the next one.
        let _ = fs::remove_file(self.data.join(system::PLACE));
        let _ = self.lock.unlock();
    }
}

/// Asks the one that is running.
fn ask(mut stream: impl Read + Write, address: &str) -> io::Result<()> {
    stream.write_all(format!("{address}\n").as_bytes())?;
    // It answers once it has the address, so that none is lost while it closes.
    stream.read_exact(&mut [0])
}

/// Passes on what another one asks for. Returns false once the browser is closing.
fn answer<T>(stream: &T, requests: &Sender<Request>, wake: impl Fn()) -> bool
where
    for<'a> &'a T: Read + Write,
{
    let Some(request) = receive(stream) else {
        return true;
    };
    if requests.send(request).is_err() {
        return false;
    }
    let mut answer = stream;
    let _ = answer.write_all(b"\n");
    wake();
    true
}

/// Returns None if it was not a request.
fn receive(stream: impl Read) -> Option<Request> {
    let mut line = String::new();
    BufReader::new(stream.take(LONGEST))
        .read_line(&mut line)
        .ok()?;
    match line.strip_suffix('\n')? {
        "" => Some(Request::Open(None)),
        FRONT => Some(Request::Front),
        address => Some(Request::Open(Some(Url::parse(address).ok()?))),
    }
}

#[cfg(unix)]
mod socket {
    use std::fs::{DirBuilder, Permissions};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};

    use super::*;

    pub const PLACE: &str = "running.socket";

    pub fn create_folder(data: &Path) -> io::Result<()> {
        DirBuilder::new().recursive(true).mode(0o700).create(data)
    }

    pub fn hand_over(data: &Path, address: &str) -> io::Result<()> {
        let stream = UnixStream::connect(data.join(PLACE))?;
        limit(&stream)?;
        ask(stream, address)
    }

    pub fn listen(
        data: &Path,
        requests: Sender<Request>,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<()> {
        let place = data.join(PLACE);
        // From one that did not end properly. Nobody listens on it, as this one has the lock.
        let _ = fs::remove_file(&place);
        let listener = UnixListener::bind(&place)?;
        let _ = fs::set_permissions(&place, Permissions::from_mode(0o600));
        thread::Builder::new().name("Links".into()).spawn(move || {
            for stream in listener.incoming().flatten() {
                if limit(&stream).is_ok() && !answer(&stream, &requests, &wake) {
                    return;
                }
            }
        })?;
        Ok(())
    }

    fn limit(stream: &UnixStream) -> io::Result<()> {
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))
    }
}

#[cfg(windows)]
mod pipe {
    use std::fs::OpenOptions;
    use std::hash::{BuildHasher, RandomState};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ptr::null;
    use std::sync::mpsc;

    use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    use super::*;

    /// A file with the name of the pipe. All users see the names of pipes that exist, and can make
    /// some themselves, but only this user can write here.
    pub const PLACE: &str = "running.pipe";
    const START: &str = r"\\.\pipe\sanderling-";
    const BUFFER: u32 = 4096;

    pub fn create_folder(data: &Path) -> io::Result<()> {
        fs::create_dir_all(data)
    }

    pub fn hand_over(data: &Path, address: &str) -> io::Result<()> {
        let name = fs::read_to_string(data.join(PLACE))?;
        if !name.starts_with(START) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let pipe = OpenOptions::new()
            .read(true)
            .write(true)
            // It may ask who this is, but not act for them.
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)?;
        let mut process = 0;
        // SAFETY: the pipe is open, and `process` outlives the call. Only the program in front may
        // let another one come there. If that fails, the window stays behind others.
        unsafe {
            if GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut process) != 0 {
                AllowSetForegroundWindow(process);
            }
        }
        // Pipes have no time limit of their own.
        let (sender, answer) = mpsc::channel();
        let address = address.to_owned();
        thread::spawn(move || sender.send(ask(pipe, &address)));
        answer
            .recv_timeout(PATIENCE)
            .map_err(|_| io::ErrorKind::TimedOut)?
    }

    pub fn listen(
        data: &Path,
        requests: Sender<Request>,
        wake: impl Fn() + Clone + Send + 'static,
    ) -> io::Result<()> {
        let random = || RandomState::new().hash_one(0);
        let name = format!("{START}{:016x}{:016x}", random(), random());
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut pipe = create(&wide, FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        // A reader never sees half a name.
        let new = data.join("running.new");
        fs::write(&new, name)?;
        fs::rename(new, data.join(PLACE))?;
        thread::Builder::new().name("Links".into()).spawn(move || {
            loop {
                // SAFETY: the pipe is open, and nothing else uses it.
                let is_connected =
                    unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) != 0 }
                        || io::Error::last_os_error().raw_os_error()
                            == Some(ERROR_PIPE_CONNECTED as i32);
                // Before the answer, so that there always is one for the next.
                let next = match create(&wide, 0) {
                    Ok(next) => next,
                    Err(error) => {
                        eprintln!("sanderling: links from other programs will not open: {error}");
                        return;
                    }
                };
                let connected = std::mem::replace(&mut pipe, next);
                if !is_connected {
                    // The other one has left already.
                    continue;
                }
                let (requests, wake) = (requests.clone(), wake.clone());
                // One that says nothing holds up only its own thread.
                let _ = thread::Builder::new().name("Link".into()).spawn(move || {
                    answer(&connected, &requests, wake);
                    // Waits until the answer has been read. Closing would throw it away.
                    let _ = connected.sync_all();
                });
            }
        })?;
        Ok(())
    }

    /// One end of the pipe, for one other program. Without other rules, Windows lets only this
    /// user and administrators write to it.
    fn create(name: &[u16], flags: u32) -> io::Result<File> {
        // SAFETY: the name ends with a zero, and nobody else owns the new handle.
        unsafe {
            let pipe = CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | flags,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                null(),
            );
            if pipe == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(File::from_raw_handle(pipe))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("sanderling-{name}-{}", std::process::id()))
    }

    /// Sends something that is not a request, and leaves.
    fn send(data: &Path, text: &str) {
        #[cfg(unix)]
        let mut stream = std::os::unix::net::UnixStream::connect(data.join(system::PLACE)).unwrap();
        #[cfg(windows)]
        let mut stream = {
            let name = fs::read_to_string(data.join(system::PLACE)).unwrap();
            let started = Instant::now();
            loop {
                match fs::OpenOptions::new().write(true).open(&name) {
                    Ok(stream) => break stream,
                    // Between two that connect, the pipe is busy for a moment.
                    Err(error) => assert!(started.elapsed() < LONGEST_WAIT, "{error}"),
                }
                thread::sleep(BETWEEN_TRIES);
            }
        };
        stream.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn handing_over() {
        let data = folder("running");
        let url = Url::parse("https://example.com/a?b=c#d").unwrap();
        let first = become_only(&data, None).unwrap().unwrap();
        let (sender, requests) = mpsc::channel();
        first.listen(sender, || {});
        assert!(become_only(&data, Some(&url)).unwrap().is_none());
        assert!(become_only(&data, None).unwrap().is_none());
        assert_eq!(requests.recv().unwrap(), Request::Open(Some(url.clone())));
        assert_eq!(requests.recv().unwrap(), Request::Open(None));

        assert!(is_running(&data).unwrap() && bring_to_front(&data));
        assert_eq!(requests.recv().unwrap(), Request::Front);

        for text in ["", "no address\n", "https://example.com/not-all"] {
            send(&data, text);
        }
        // Longer than the buffers in between.
        let long = Url::parse(&format!("data:text/plain,{}", "a".repeat(300_000))).unwrap();
        assert!(become_only(&data, Some(&long)).unwrap().is_none());
        assert_eq!(requests.recv().unwrap(), Request::Open(Some(long)));
        assert!(requests.try_recv().is_err());

        // While it closes, the next one waits for it.
        drop(requests);
        let next = thread::spawn({
            let data = data.clone();
            move || become_only(&data, None).unwrap().is_some()
        });
        thread::sleep(Duration::from_millis(300));
        assert!(!next.is_finished());
        drop(first);
        assert!(next.join().unwrap());
        assert!(!is_running(&data).unwrap() && !bring_to_front(&data));
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn folders_of_their_own() {
        let folders = [folder("one"), folder("two")];
        let url = Url::parse("https://example.com/").unwrap();
        let running = folders.each_ref().map(|data| {
            let only = become_only(data, None).unwrap().unwrap();
            let (sender, requests) = mpsc::channel();
            only.listen(sender, || {});
            (only, requests)
        });
        assert!(become_only(&folders[1], Some(&url)).unwrap().is_none());
        assert_eq!(running[1].1.recv().unwrap(), Request::Open(Some(url)));
        assert!(running[0].1.try_recv().is_err());
        drop(running);
        for data in folders {
            fs::remove_dir_all(data).unwrap();
        }
    }
}
