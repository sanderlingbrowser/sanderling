//! What the whole browser takes of the computer: this process and those that it has started.

use std::io;
use std::time::Duration;

use crate::memory;

/// What the processes have taken since each of them started.
#[derive(Clone, Copy, Debug, Default)]
pub struct Resources {
    pub processes: usize,
    /// Without what processes share, and without the memory of the graphics card.
    pub memory_bytes: u64,
    /// The time that processors have worked for them. It can go down when one of them ends.
    pub processor_time: Duration,
}

/// Takes about a millisecond. Those that end meanwhile are left out.
pub fn current() -> Resources {
    let mut all = Resources::default();
    for id in processes() {
        let Ok(memory) = memory::of_process(id) else {
            continue;
        };
        all.processes += 1;
        all.memory_bytes += memory.private_bytes;
        all.processor_time += processor_time(id).unwrap_or_default();
    }
    all
}

/// This one, and all that came from it.
fn processes() -> Vec<u32> {
    let mut found = vec![std::process::id()];
    #[cfg(windows)]
    found.extend(memory::page_processes());
    #[cfg(target_os = "linux")]
    {
        let all = std::fs::read_dir("/proc").into_iter().flatten().flatten();
        let all: Vec<(u32, u32)> = all
            .filter_map(|entry| {
                let id = entry.file_name().to_str()?.parse().ok()?;
                Some((id, stat(id, 1).ok()?.first().copied()?.try_into().ok()?))
            })
            .collect();
        add_children(&mut found, |parent| {
            let of_it = all.iter().filter(|(_, its_parent)| *its_parent == parent);
            of_it.map(|(id, _)| *id).collect()
        });
    }
    #[cfg(target_os = "macos")]
    add_children(&mut found, children);
    found
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn add_children(found: &mut Vec<u32>, children: impl Fn(u32) -> Vec<u32>) {
    let mut next = 0;
    while let Some(&parent) = found.get(next) {
        for child in children(parent) {
            if !found.contains(&child) {
                found.push(child);
            }
        }
        next += 1;
    }
}

/// The numbers in /proc/ID/stat after the name and the state, up to this many: the parent is the
/// first of them.
#[cfg(target_os = "linux")]
fn stat(id: u32, count: usize) -> io::Result<Vec<u64>> {
    let text = std::fs::read_to_string(format!("/proc/{id}/stat"))?;
    // The name can have spaces and brackets in it.
    let (_, rest) = text.rsplit_once(')').ok_or(io::ErrorKind::InvalidData)?;
    let numbers = rest.split_whitespace().skip(1).take(count);
    // Some can be negative, but none of those that are used here.
    Ok(numbers
        .map(|number| number.parse().unwrap_or_default())
        .collect())
}

#[cfg(target_os = "linux")]
fn processor_time(id: u32) -> io::Result<Duration> {
    let numbers = stat(id, 12)?;
    let [.., user, system] = numbers[..] else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    // SAFETY: it only returns a number.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1);
    Ok(Duration::from_secs_f64(
        (user + system) as f64 / ticks as f64,
    ))
}

#[cfg(target_os = "macos")]
fn children(parent: u32) -> Vec<u32> {
    /// From sys/proc_info.h: those of one parent.
    const PROC_PPID_ONLY: u32 = 6;
    let mut ids = [0_i32; 256];
    // SAFETY: the system writes no more than the size that it is given.
    let size = unsafe {
        let size = size_of_val(&ids) as i32;
        libc::proc_listpids(PROC_PPID_ONLY, parent, ids.as_mut_ptr().cast(), size)
    };
    let count = usize::try_from(size).unwrap_or(0) / size_of::<i32>();
    let ids = ids.iter().take(count);
    ids.filter_map(|&id| u32::try_from(id).ok())
        .filter(|&id| id != 0)
        .collect()
}

#[cfg(target_os = "macos")]
fn processor_time(id: u32) -> io::Result<Duration> {
    let id = i32::try_from(id).map_err(io::Error::other)?;
    // SAFETY: both structures are plain numbers, for which zero is fine, and of the kinds that the
    // system writes there.
    let (usage, base) = unsafe {
        let mut usage: libc::rusage_info_v4 = std::mem::zeroed();
        if libc::proc_pid_rusage(id, libc::RUSAGE_INFO_V4, (&raw mut usage).cast()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut base = TimeBase { above: 0, below: 0 };
        mach_timebase_info(&mut base);
        (usage, base)
    };
    // It counts in the steps of the processor's clock, which are not nanoseconds on Apple silicon.
    let steps = u128::from(usage.ri_user_time + usage.ri_system_time);
    let nanoseconds = steps * u128::from(base.above) / u128::from(base.below.max(1));
    Ok(Duration::from_nanos(nanoseconds as u64))
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct TimeBase {
    above: u32,
    below: u32,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn mach_timebase_info(info: *mut TimeBase) -> i32;
}

#[cfg(windows)]
fn processor_time(id: u32) -> io::Result<Duration> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let mut times = [FILETIME::default(); 4];
    let [made, ended, system, user] = &mut times;
    // SAFETY: the handle is checked before use and closed once, and the four are valid.
    let is_right = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let is_right = GetProcessTimes(process, made, ended, system, user) != 0;
        CloseHandle(process);
        is_right
    };
    if !is_right {
        return Err(io::ErrorKind::Other.into());
    }
    // In steps of 100 nanoseconds.
    let steps =
        |time: &FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    Ok(Duration::from_nanos(
        (steps(&times[2]) + steps(&times[3])) * 100,
    ))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn processor_time(_: u32) -> io::Result<Duration> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn counts_what_this_program_takes() {
        let before = current();
        assert!(
            before.processes >= 1 && before.memory_bytes > 100_000,
            "{before:?}"
        );
        let start = Instant::now();
        let mut number = 1_u64;
        while start.elapsed() < Duration::from_millis(300) {
            number = std::hint::black_box(number.wrapping_mul(31));
        }
        let worked = current()
            .processor_time
            .saturating_sub(before.processor_time);
        // Other tests work beside this one, and the machine may be busy.
        assert!(worked > Duration::from_millis(30), "{worked:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn counts_the_others() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let has_it = processes().contains(&child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(has_it);
    }
}
