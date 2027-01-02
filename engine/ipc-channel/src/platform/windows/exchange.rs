//! Sanderling: how handles get from one process to another.
//!
//! As published, a sender opens the process of the receiver to put handles into it, and the other
//! way round. A process in a sandbox must not be able to do that: whoever can duplicate handles
//! out of the browser's process can take over the browser.
//!
//! Here a message only names a ticket, a random number, and the handles go through the browser's
//! process. The browser has a [`Link`] to each content process, a pipe of its own. A content
//! process deposits handles by writing their numbers to the link, and the browser takes them out
//! of that process. To redeem a ticket, a content process asks over its link, and the browser puts
//! the handles into it. So only the browser opens other processes, and it only ever touches
//! handles that a content process has given away, or that somebody else has given to it.
//!
//! The browser also makes the pipes for the channels of content processes, as Windows does not let
//! a sandbox with the fewest rights make pipes with a name.
//!
//! What a content process writes is not trusted.

use std::collections::HashMap;
use std::ffi::c_void;
use std::{io, iter};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use uuid::Uuid;
use windows::core::{Error as WinError, PCSTR};
use windows::Win32::Foundation::{
    DuplicateHandle, SetHandleInformation, DUPLICATE_CLOSE_SOURCE, DUPLICATE_HANDLE_OPTIONS,
    DUPLICATE_SAME_ACCESS, ERROR_INVALID_DATA, ERROR_INVALID_HANDLE, ERROR_TIMEOUT, HANDLE,
    HANDLE_FLAGS, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileA, GetFileType, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_MODE, FILE_TYPE_PIPE, FILE_TYPE_UNKNOWN,
    OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    CreateNamedPipeA, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::GetCurrentProcess;

use super::{make_pipe, make_pipe_id, make_pipe_name, OsIpcReceiver, WinHandle};

/// The most handles in one message. Real messages have a few.
const MAX_HANDLES: usize = 4096;

/// Even with so many, each with a size of up to 10 bytes, a message fits into the pipe. Only its data
/// can be too large, and goes as shared memory then. So [`super::Message::is_too_large`] refuses
/// nothing that is sent.
const _: () = assert!(MAX_HANDLES * 10 + 1024 <= super::PIPE_BUFFER_SIZE);

/// How long to wait for the handles of a ticket. They are always deposited before the message with
/// the ticket is sent, so this only happens with tickets that were made up.
const PATIENCE: Duration = Duration::from_secs(5);

/// Tickets that nobody has redeemed for this long belong to messages that nobody will read.
const FORGOTTEN: Duration = Duration::from_secs(600);

/// How often to look for forgotten tickets.
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// The ticket for the first receiver of a content process.
const FIRST_TICKET: u128 = 0;

const DEPOSIT: u8 = 1;
const REDEEM: u8 = 2;
const MAKE_PIPES: u8 = 3;
const DISCARD: u8 = 4;
/// What to do, the ticket, and the number of handles.
const REQUEST_SIZE: usize = 1 + 16 + 4;

struct Deposit {
    handles: Vec<WinHandle>,
    /// Whether they come from a content process, which may keep handles to the same things.
    from_content: bool,
    at: Instant,
}

static DEPOSITS: Mutex<Option<HashMap<u128, Deposit>>> = Mutex::new(None);
static NEW_DEPOSIT: Condvar = Condvar::new();
static LAST_LOOK: Mutex<Option<Instant>> = Mutex::new(None);

/// Channels are often made several at once, and each question to the browser takes time.
/// Sanderling: larger batch reduces synchronous `MAKE_PIPES` roundtrips across the handle link.
const PIPES_AT_ONCE: usize = 32;

/// Pipes that the browser has made for this content process, and that are not in use yet.
static SPARE_PIPES: Mutex<Vec<(WinHandle, WinHandle)>> = Mutex::new(Vec::new());

/// In a content process, its end of the link.
static BROWSER: OnceLock<Mutex<WinHandle>> = OnceLock::new();

/// Gives handles away. Whoever has the ticket can redeem it, once.
pub(super) fn deposit(handles: Vec<WinHandle>) -> Result<u128, WinError> {
    let ticket = Uuid::new_v4().as_u128();
    if let Some(browser) = BROWSER.get() {
        let mut bytes = request(DEPOSIT, ticket, handles.len());
        for handle in handles {
            // From now on it belongs to the browser, which closes it here when it takes it.
            bytes.extend_from_slice(&(WinHandle::into_raw(handle).0 as u64).to_le_bytes());
        }
        write_all(&lock(browser), &bytes)?;
    } else {
        store(ticket, handles, false);
    }
    Ok(ticket)
}

/// The handles of a ticket, and whether they come from a content process.
pub(super) fn redeem(ticket: u128) -> Result<(Vec<WinHandle>, bool), WinError> {
    let Some(browser) = BROWSER.get() else {
        let deposit = withdraw(ticket)?;
        return Ok((deposit.handles, deposit.from_content));
    };
    Ok((ask(browser, REDEEM, ticket)?, false))
}

/// Closes the handles of a ticket that nobody will redeem.
pub(super) fn discard(ticket: u128) {
    if let Some(browser) = BROWSER.get() {
        // If this fails, the browser has gone, and the handles with it.
        let _ = write_all(&lock(browser), &request(DISCARD, ticket, 0));
    } else {
        // They are closed after the lock is free again.
        let _deposit = lock(&DEPOSITS).get_or_insert_default().remove(&ticket);
    }
}

/// In a content process, the receiving and the sending end of a new pipe.
pub(super) fn new_pipe() -> Option<Result<(WinHandle, WinHandle), WinError>> {
    let browser = BROWSER.get()?;
    if let Some(pipe) = lock(&SPARE_PIPES).pop() {
        return Some(Ok(pipe));
    }
    Some(ask(browser, MAKE_PIPES, 0).and_then(|handles| {
        let mut handles = handles.into_iter();
        let mut pipes = iter::from_fn(|| Some((handles.next()?, handles.next()?)));
        let pipe = pipes.next().ok_or_else(|| error(ERROR_INVALID_DATA.0))?;
        lock(&SPARE_PIPES).extend(pipes);
        Ok(pipe)
    }))
}

/// Asks the browser for handles.
fn ask(browser: &Mutex<WinHandle>, what: u8, ticket: u128) -> Result<Vec<WinHandle>, WinError> {
    let browser = lock(browser);
    write_all(&browser, &request(what, ticket, 0))?;
    let count = u32::from_le_bytes(read_array(&browser)?) as usize;
    if count == 0 {
        return Err(error(ERROR_INVALID_HANDLE.0));
    }
    let mut handles = Vec::with_capacity(count);
    for _ in 0..count {
        let raw = u64::from_le_bytes(read_array(&browser)?);
        handles.push(WinHandle::new(HANDLE(raw as _)));
    }
    Ok(handles)
}

fn store(ticket: u128, handles: Vec<WinHandle>, from_content: bool) {
    lock(&DEPOSITS).get_or_insert_default().insert(
        ticket,
        Deposit {
            handles,
            from_content,
            at: Instant::now(),
        },
    );
    NEW_DEPOSIT.notify_all();
    let is_time = {
        let mut last_look = lock(&LAST_LOOK);
        let is_time = last_look.is_none_or(|last_look| last_look.elapsed() > LOOK_EVERY);
        if is_time {
            *last_look = Some(Instant::now());
        }
        is_time
    };
    if is_time {
        drop_forgotten();
    }
}

fn withdraw(ticket: u128) -> Result<Deposit, WinError> {
    let deadline = Instant::now() + PATIENCE;
    let mut deposits = lock(&DEPOSITS);
    loop {
        if let Some(deposit) = deposits.get_or_insert_default().remove(&ticket) {
            return Ok(deposit);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(error(ERROR_TIMEOUT.0));
        }
        deposits = NEW_DEPOSIT
            .wait_timeout(deposits, left)
            .unwrap_or_else(|error| error.into_inner())
            .0;
    }
}

fn drop_forgotten() {
    // The handles are closed after the lock is free again.
    let _forgotten: Vec<Deposit> = lock(&DEPOSITS)
        .get_or_insert_default()
        .extract_if(|_, deposit| deposit.at.elapsed() > FORGOTTEN)
        .map(|(_, deposit)| deposit)
        .collect();
}

/// The browser's connection to a content process that is about to start.
pub struct Link {
    browser_end: WinHandle,
    content_end: WinHandle,
    first_receiver: WinHandle,
}

impl Link {
    /// The content process gets `receiver` from [`join`].
    pub(crate) fn new(receiver: OsIpcReceiver) -> io::Result<Self> {
        let name = make_pipe_name(&make_pipe_id());
        let name = PCSTR::from_raw(name.as_ptr().cast());
        // SAFETY: the name ends with a zero byte and outlives the calls. The handles are checked,
        // and owned from then on.
        unsafe {
            let browser_end = WinHandle::new(CreateNamedPipeA(
                name,
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                None,
            )?);
            let content_end = WinHandle::new(CreateFileA(
                name,
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                None,
            )?);
            SetHandleInformation(
                content_end.as_raw(),
                HANDLE_FLAG_INHERIT.0,
                HANDLE_FLAGS(HANDLE_FLAG_INHERIT.0),
            )?;
            Ok(Self {
                browser_end,
                content_end,
                first_receiver: receiver.into_handle()?,
            })
        }
    }

    /// The end for the content process. It has to inherit this handle, and to be told its number.
    pub fn content_end(&self) -> *mut c_void {
        self.content_end.as_raw().0
    }

    /// Serves the content process on a thread, until it ends. `process` must allow
    /// `PROCESS_DUP_HANDLE`.
    pub fn serve(self, process: OwnedHandle) -> io::Result<()> {
        let Self {
            browser_end,
            content_end,
            first_receiver,
        } = self;
        // Otherwise the pipe would not end with the process.
        drop(content_end);
        let mut first_receiver = Some(first_receiver);
        thread::Builder::new()
            .name("HandleExchange".to_owned())
            .stack_size(128 * 1024)
            .spawn(move || {
                let content = Content {
                    pipe: browser_end,
                    process,
                };
                while content.serve_one(&mut first_receiver).is_ok() {}
                drop_forgotten();
            })?;
        Ok(())
    }
}

/// A content process, seen from the browser.
struct Content {
    pipe: WinHandle,
    process: OwnedHandle,
}

impl Content {
    /// Any mistake in what the process writes ends the link, as only a process that has been taken
    /// over makes one.
    fn serve_one(&self, first_receiver: &mut Option<WinHandle>) -> Result<(), WinError> {
        let header: [u8; REQUEST_SIZE] = read_array(&self.pipe)?;
        let ticket = u128::from_le_bytes(header[1..17].try_into().unwrap());
        let count = u32::from_le_bytes(header[17..].try_into().unwrap()) as usize;
        match header[0] {
            DEPOSIT if (1..=MAX_HANDLES).contains(&count) && ticket != FIRST_TICKET => {
                let mut numbers = vec![0; count * 8];
                read_exact(&self.pipe, &mut numbers)?;
                let handles = numbers
                    .chunks_exact(8)
                    .map(|number| self.take(u64::from_le_bytes(number.try_into().unwrap())))
                    .collect::<Result<Vec<_>, _>>()?;
                store(ticket, handles, true);
                Ok(())
            },
            REDEEM => {
                let handles = if ticket == FIRST_TICKET {
                    first_receiver.take().map(|handle| vec![handle])
                } else {
                    withdraw(ticket).ok().map(|deposit| deposit.handles)
                };
                self.answer(handles.unwrap_or_default())
            },
            DISCARD => {
                let _deposit = lock(&DEPOSITS).get_or_insert_default().remove(&ticket);
                Ok(())
            },
            MAKE_PIPES => {
                let mut handles = Vec::with_capacity(PIPES_AT_ONCE * 2);
                for _ in 0..PIPES_AT_ONCE {
                    let (receiver, sender) = make_pipe()?;
                    handles.extend([receiver, sender]);
                }
                self.answer(handles)
            },
            _ => Err(error(ERROR_INVALID_DATA.0)),
        }
    }

    fn answer(&self, handles: Vec<WinHandle>) -> Result<(), WinError> {
        let mut answer = (handles.len() as u32).to_le_bytes().to_vec();
        for handle in handles {
            answer.extend_from_slice(&(self.give(handle)? as u64).to_le_bytes());
        }
        write_all(&self.pipe, &answer)
    }

    /// Moves a handle from the content process to this one.
    fn take(&self, number: u64) -> Result<WinHandle, WinError> {
        // Numbers such as -1 stand for the calling process or thread. Windows would look at them
        // from here, and we would hand out the browser itself. Real handles are small multiples
        // of four.
        if number == 0 || number > i32::MAX as u64 || number % 4 != 0 {
            return Err(error(ERROR_INVALID_HANDLE.0));
        }
        let content = HANDLE(self.process.as_raw_handle());
        // SAFETY: both processes are open, and the number is not one of the special ones.
        unsafe {
            duplicate(
                content,
                HANDLE(number as _),
                GetCurrentProcess(),
                DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE,
            )
        }
        .map(WinHandle::new)
    }

    /// Moves a handle from this process to the content process.
    fn give(&self, handle: WinHandle) -> Result<usize, WinError> {
        let content = HANDLE(self.process.as_raw_handle());
        // SAFETY: both processes are open. `handle` is ours, and is closed when it is dropped.
        unsafe {
            duplicate(
                GetCurrentProcess(),
                handle.as_raw(),
                content,
                DUPLICATE_SAME_ACCESS,
            )
        }
        .map(|handle| handle.0 as usize)
    }
}

unsafe fn duplicate(
    from: HANDLE,
    handle: HANDLE,
    to: HANDLE,
    options: DUPLICATE_HANDLE_OPTIONS,
) -> Result<HANDLE, WinError> {
    let mut new_handle = INVALID_HANDLE_VALUE;
    DuplicateHandle(from, handle, to, &mut new_handle, 0, false, options)?;
    Ok(new_handle)
}

/// Makes this a content process. Call it once, before anything else uses channels.
///
/// # Safety
///
/// `content_end` must be the number of the handle from [`Link::content_end`], and nothing else may
/// use it.
pub(crate) unsafe fn join(content_end: *mut c_void) -> io::Result<OsIpcReceiver> {
    let handle = WinHandle::new(HANDLE(content_end));
    if BROWSER.set(Mutex::new(handle)).is_err() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let (mut handles, _) = redeem(FIRST_TICKET)?;
    Ok(OsIpcReceiver::from_handle(handles.remove(0)))
}

/// What a handle stands for.
pub(super) enum Kind {
    Pipe,
    /// No file of any kind, such as shared memory, also that of the graphics card.
    System,
    Other,
}

/// Somebody else's process could have sent anything.
pub(super) fn kind(handle: &WinHandle) -> Kind {
    // SAFETY: the handle is open.
    match unsafe { GetFileType(handle.as_raw()) } {
        FILE_TYPE_PIPE => Kind::Pipe,
        FILE_TYPE_UNKNOWN if handle.is_valid() => Kind::System,
        _ => Kind::Other,
    }
}

fn request(what: u8, ticket: u128, count: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(REQUEST_SIZE + count * 8);
    bytes.push(what);
    bytes.extend_from_slice(&ticket.to_le_bytes());
    bytes.extend_from_slice(&(count as u32).to_le_bytes());
    bytes
}

fn write_all(pipe: &WinHandle, mut bytes: &[u8]) -> Result<(), WinError> {
    while !bytes.is_empty() {
        let mut written = 0;
        // SAFETY: the handle is open, and the pipe is not used for overlapped operations.
        unsafe { WriteFile(pipe.as_raw(), Some(bytes), Some(&mut written), None)? };
        bytes = &bytes[written as usize..];
    }
    Ok(())
}

fn read_exact(pipe: &WinHandle, mut bytes: &mut [u8]) -> Result<(), WinError> {
    while !bytes.is_empty() {
        let mut read = 0;
        // SAFETY: as in `write_all`.
        unsafe { ReadFile(pipe.as_raw(), Some(&mut *bytes), Some(&mut read), None)? };
        bytes = &mut bytes[read as usize..];
    }
    Ok(())
}

fn read_array<const N: usize>(pipe: &WinHandle) -> Result<[u8; N], WinError> {
    let mut bytes = [0; N];
    read_exact(pipe, &mut bytes)?;
    Ok(bytes)
}

fn error(code: u32) -> WinError {
    WinError::from_hresult(windows::core::HRESULT::from_win32(code))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}
