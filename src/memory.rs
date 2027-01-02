//! How much memory a process is using, as the operating system counts it.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use servo::profile_traits::mem::MemoryReportResult;
use servo::{GenericCallback, Servo};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Memory {
    /// Memory that belongs to the process alone. This is the number to compare.
    pub private_bytes: u64,
    /// Memory currently held in RAM, including pages shared with other processes.
    pub resident_bytes: u64,
    /// The highest `resident_bytes` has been since the process started.
    pub peak_resident_bytes: u64,
}

/// The memory of this process.
pub fn current() -> io::Result<Memory> {
    of_process(std::process::id())
}

/// How much memory the system could still give to programs, in bytes, or None if it does not say.
#[cfg(windows)]
pub fn available() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` says how large it is.
    let is_known = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
    // The second is what may still be promised, which can run out first.
    is_known.then(|| status.ullAvailPhys.min(status.ullAvailPageFile))
}

#[cfg(target_os = "linux")]
pub fn available() -> Option<u64> {
    let all = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = all.lines().find_map(|line| line.strip_prefix("MemAvailable:"))?;
    Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

#[cfg(target_os = "macos")]
pub fn available() -> Option<u64> {
    fn number<T: Default>(name: &std::ffi::CStr) -> Option<T> {
        let mut value = T::default();
        let mut size = size_of::<T>();
        // SAFETY: `value` has room for `size` bytes, and any number is fine for it.
        let result = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&raw mut value).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (result == 0 && size == size_of::<T>()).then_some(value)
    }
    let percent = number::<i32>(c"kern.memorystatus_level")?;
    let all = number::<u64>(c"hw.memsize")?;
    Some(all / 100 * u64::try_from(percent).ok()?)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn available() -> Option<u64> {
    None
}

/// How often [`report`] is called when there is a [`report_file`].
pub const REPORT_EVERY: Duration = Duration::from_secs(30);

/// For tests: the file in which to write down what takes the memory. The addresses of pages are in
/// it, so nothing is written unless this is set.
pub fn report_file() -> Option<PathBuf> {
    std::env::var_os("SANDERLING_MEMORY_REPORT").map(PathBuf::from)
}

/// Asks all parts of the engine how much memory they use, and adds a line of JSON to the
/// [`report_file`] once they have answered. Measuring keeps pages busy for a moment.
pub fn report(servo: &Servo) {
    let Some(file) = report_file() else {
        return;
    };
    let callback = GenericCallback::new(move |result| {
        let Ok(result) = result else {
            return;
        };
        let line = summary(&result);
        let written = std::fs::File::options()
            .create(true)
            .append(true)
            .open(&file)
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(error) = written {
            eprintln!("could not write {}: {error}", file.display());
        }
    });
    if let Ok(callback) = callback {
        servo.create_memory_report(callback);
    }
}

/// Sums in KiB, once by kind for all pages together and once by page.
fn summary(result: &MemoryReportResult) -> serde_json::Value {
    let mut by_kind = BTreeMap::<String, usize>::new();
    let mut by_page = BTreeMap::<String, usize>::new();
    for report in result.results.iter().flat_map(|process| &process.reports) {
        let (pages, kind): (Vec<&String>, Vec<&String>) =
            (report.path.iter()).partition(|part| part.contains("url("));
        let kind = kind.into_iter().map(String::as_str).collect::<Vec<_>>();
        *by_kind.entry(kind.join("/")).or_default() += report.size / 1024;
        if let Some(page) = pages.first() {
            let page = page.chars().take(200).collect();
            *by_page.entry(page).or_default() += report.size / 1024;
        }
    }
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).ok();
    serde_json::json!({
        "time": seconds.map(|time| time.as_secs()),
        "process": current().ok(),
        "kib_by_kind": by_kind,
        "kib_by_page": by_page,
    })
}

/// How long after the user has last touched a window the memory is set aside.
const IDLE: Duration = Duration::from_secs(60);
/// For how long to look before that whether pages move.
const LOOK: Duration = Duration::from_secs(1);
/// A clock on a page draws one picture in that time, and a blinking cursor two.
const MOST_PICTURES: u32 = 4;

/// Whether anybody needs the memory. This is about all windows, as they share it.
struct Use {
    used_at: Cell<Instant>,
    is_set_aside: Cell<bool>,
    /// How many pictures pages have drawn.
    pictures: Cell<u32>,
    /// When the look at the pages began, and how many pictures there were then.
    look: Cell<Option<(Instant, u32)>>,
}

thread_local! {
    /// Only the thread with the windows has a use for this.
    static USE: Use = Use::new(Instant::now());
}

/// To be called when the user types, clicks or moves the mouse in a window.
pub fn note_use() {
    USE.with(|memory| memory.note_use(Instant::now()));
}

/// To be called when a page has drawn a picture.
pub fn note_picture() {
    USE.with(Use::note_picture);
}

/// Sets the memory aside if nobody needs it. Returns when to ask again.
pub fn set_aside_when_idle(now: Instant) -> Option<Instant> {
    USE.with(|memory| {
        let next = memory.next_look(now);
        if next.is_none() && !memory.is_set_aside.replace(true) {
            set_aside();
        }
        next
    })
}

impl Use {
    fn new(now: Instant) -> Self {
        Self {
            used_at: Cell::new(now),
            is_set_aside: Cell::default(),
            pictures: Cell::default(),
            look: Cell::default(),
        }
    }

    fn note_use(&self, now: Instant) {
        self.used_at.set(now);
        self.look.set(None);
        self.is_set_aside.set(false);
    }

    fn note_picture(&self) {
        self.pictures.set(self.pictures.get().wrapping_add(1));
    }

    /// When to come again, or `None` if nobody needs the memory. Somebody can play a game with a
    /// gamepad or watch a video for a long time, and would see it stop until all is back.
    fn next_look(&self, now: Instant) -> Option<Instant> {
        if self.is_set_aside.get() {
            return None;
        }
        let idle_at = self.used_at.get() + IDLE;
        if idle_at > now {
            return Some(idle_at);
        }
        let pictures = self.pictures.get();
        let Some((began, before)) = self.look.get() else {
            self.look.set(Some((now, pictures)));
            return Some(now + LOOK);
        };
        if began + LOOK > now {
            return Some(began + LOOK);
        }
        if pictures.wrapping_sub(before) <= MOST_PICTURES {
            return None;
        }
        // As if the user had touched it.
        self.used_at.set(now);
        self.look.set(None);
        Some(now + IDLE)
    }
}

/// Tells the system that nothing in the memory of this process and those of its pages will be needed
/// soon. Windows then compresses it, to about a quarter, when other programs could use the room, and
/// brings back what is touched. The pictures of an idle page and most of its data are never touched.
#[cfg(windows)]
pub fn set_aside() {
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: the handle always means this process and needs no closing. The memory keeps its
    // contents.
    unsafe { K32EmptyWorkingSet(GetCurrentProcess()) };
    set_aside_pages_except(&[]);
}

/// The same for the memory of pages alone, except those in `others`. See [`page_processes`].
#[cfg(windows)]
pub fn set_aside_pages_except(others: &[u32]) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
    };

    for id in page_processes() {
        if others.contains(&id) {
            continue;
        }
        // SAFETY: the handle is checked, and closed after its only use.
        unsafe {
            let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA;
            let process = OpenProcess(rights, 0, id);
            if !process.is_null() {
                K32EmptyWorkingSet(process);
                CloseHandle(process);
            }
        }
    }
}

/// The processes that this one has started from its own program, which show pages.
#[cfg(windows)]
pub fn page_processes() -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let own_id = std::process::id();
    let own_name = std::env::current_exe().ok();
    let own_name = own_name.as_deref().and_then(|path| path.file_name());
    let Some(own_name) = own_name.and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    // SAFETY: the snapshot is checked and closed, and `entry` says how large it is.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut has_entry = Process32FirstW(snapshot, &mut entry) != 0;
        while has_entry {
            let name = entry.szExeFile.split(|&letter| letter == 0).next();
            let name = String::from_utf16_lossy(name.unwrap_or_default());
            // Windows uses the numbers of ended processes again, so the parent is not enough.
            if entry.th32ParentProcessID == own_id && name.eq_ignore_ascii_case(own_name) {
                found.push(entry.th32ProcessID);
            }
            has_entry = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    found
}

/// Other systems decide by themselves what to compress.
#[cfg(not(windows))]
pub fn set_aside() {}

#[cfg(not(windows))]
pub fn page_processes() -> Vec<u32> {
    Vec::new()
}

#[cfg(windows)]
pub fn of_process(id: u32) -> io::Result<Memory> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size,
        ..Default::default()
    };
    // SAFETY: `counters` is a valid, writable structure of `size` bytes, and the
    // call accepts the extended structure when it is given the extended size.
    // The handle is checked before use and closed once.
    let result = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ok = GetProcessMemoryInfo(
            process,
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        );
        let result = if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        CloseHandle(process);
        result
    };
    result?;
    Ok(Memory {
        private_bytes: counters.PrivateUsage as u64,
        resident_bytes: counters.WorkingSetSize as u64,
        peak_resident_bytes: counters.PeakWorkingSetSize as u64,
    })
}

#[cfg(target_os = "linux")]
pub fn of_process(id: u32) -> io::Result<Memory> {
    let status = std::fs::read_to_string(format!("/proc/{id}/status"))?;
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
            .map(|kib| kib * 1024)
            .ok_or_else(|| io::Error::other(format!("no {name} in /proc/{id}/status")))
    };
    Ok(Memory {
        private_bytes: field("RssAnon")? + field("VmSwap")?,
        resident_bytes: field("VmRSS")?,
        peak_resident_bytes: field("VmHWM")?,
    })
}

/// Only for processes of the same user.
#[cfg(target_os = "macos")]
pub fn of_process(id: u32) -> io::Result<Memory> {
    let id = i32::try_from(id).map_err(io::Error::other)?;
    // SAFETY: the structure is plain numbers, for which zero is fine.
    let mut usage: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is the structure for this version.
    let result =
        unsafe { libc::proc_pid_rusage(id, libc::RUSAGE_INFO_V4, (&raw mut usage).cast()) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Memory {
        // What the Activity Monitor shows, with what is compressed.
        private_bytes: usage.ri_phys_footprint,
        resident_bytes: usage.ri_resident_size,
        // The system keeps only the highest footprint.
        peak_resident_bytes: usage.ri_lifetime_max_phys_footprint,
    })
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn of_process(_: u32) -> io::Result<Memory> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_stays_while_a_page_moves() {
        let start = Instant::now();
        let seconds = |seconds| start + Duration::from_secs(seconds);
        let memory = Use::new(start);
        assert_eq!(memory.next_look(seconds(1)), Some(seconds(60)));
        // Nobody touches a window, but a game goes on.
        assert_eq!(memory.next_look(seconds(60)), Some(seconds(61)));
        for _ in 0..60 {
            memory.note_picture();
        }
        assert_eq!(memory.next_look(seconds(61)), Some(seconds(121)));
        // It has stopped, and only a cursor blinks.
        assert_eq!(memory.next_look(seconds(121)), Some(seconds(122)));
        memory.note_picture();
        memory.note_picture();
        // The user comes back just in time.
        memory.note_use(seconds(122));
        assert_eq!(memory.next_look(seconds(122)), Some(seconds(182)));
        assert_eq!(memory.next_look(seconds(182)), Some(seconds(183)));
        assert_eq!(memory.next_look(seconds(183)), None);
    }
}
