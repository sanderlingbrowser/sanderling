//! Keeps track of every process a browser starts, so that all of them can be counted and ended.
//!
//! Browsers start many processes, and other copies of the same browser may be running that must
//! be left alone. A job object knows exactly which processes came from this program.

use std::ffi::c_void;
use std::io;
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    TerminateProcess,
};

/// Ending every process takes much less than this unless something is wrong.
const TIMEOUT: Duration = Duration::from_secs(15);

const MAX_PROCESSES: usize = 1024;

/// `JOBOBJECT_BASIC_PROCESS_ID_LIST` with room for more than one process.
#[repr(C)]
struct ProcessIds {
    assigned: u32,
    listed: u32,
    ids: [usize; MAX_PROCESSES],
}

/// The processes started by this one, and by those in turn.
///
/// Windows ends them all when the job's last handle closes. That includes this process, so the
/// handle is never closed here: Windows does it when this process exits.
pub struct Descendants {
    job: HANDLE,
}

impl Descendants {
    /// Call this before starting any process: only later ones are included.
    pub fn track() -> io::Result<Self> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the pointers are null where that is allowed, or point to `limits`, whose size
        // is given. `job` is checked before it is used.
        unsafe {
            let job = CreateJobObjectW(ptr::null(), ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            check(SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast::<c_void>(),
                size_of_val(&limits) as u32,
            ))?;
            check(AssignProcessToJobObject(job, GetCurrentProcess()))?;
            Ok(Self { job })
        }
    }

    /// The ids of the processes that are running now, without this one.
    pub fn ids(&self) -> io::Result<Vec<u32>> {
        let mut list = ProcessIds {
            assigned: 0,
            listed: 0,
            ids: [0; MAX_PROCESSES],
        };
        // SAFETY: `list` has the layout Windows expects, and its size is given. If there are more
        // processes than fit, the call fails.
        check(unsafe {
            QueryInformationJobObject(
                self.job,
                JobObjectBasicProcessIdList,
                (&raw mut list).cast::<c_void>(),
                size_of_val(&list) as u32,
                ptr::null_mut(),
            )
        })?;
        Ok(list.ids[..list.listed as usize]
            .iter()
            .map(|&id| id as u32)
            .filter(|&id| id != std::process::id())
            .collect())
    }

    /// Ends all of them and waits until they are gone.
    pub fn end(&self) -> io::Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let ids = self.ids()?;
            if ids.is_empty() {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(io::Error::other(format!("could not end processes {ids:?}")));
            }
            for id in ids {
                self.end_one(id);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Ends one process if it is still ours. Failures show up as the process staying listed.
    fn end_one(&self, id: u32) {
        // SAFETY: the handle is checked before use and closed once.
        unsafe {
            let process = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
            if process.is_null() {
                return;
            }
            // Windows may have given the id to an unrelated process since it was listed.
            let mut ours = 0;
            if IsProcessInJob(process, self.job, &mut ours) != 0 && ours != 0 {
                TerminateProcess(process, 1);
            }
            CloseHandle(process);
        }
    }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
