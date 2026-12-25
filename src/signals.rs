//! Ends the browser properly when the system asks it to, as when the user logs out. Cookies are
//! only saved then.

use std::thread;
use std::time::Duration;

const ENDING: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT];

/// Keeps these signals from ending the process. Call this before there are other threads, which
/// take it over. Programs that are started from here do not.
pub fn hold() {
    // SAFETY: the set is made before it is used.
    unsafe {
        libc::pthread_sigmask(libc::SIG_BLOCK, &ending(), std::ptr::null_mut());
    }
}

/// How long the browser has to end. Often there are two signals at once, and the second must not
/// cut that short.
const PATIENCE: Duration = Duration::from_secs(10);

/// Calls `end` for the first of them. If the process is still there some time later, the next one
/// ends it at once.
pub fn listen(end: impl FnOnce() + Send + 'static) {
    let listening = thread::Builder::new().name("Signals".into()).spawn(move || {
        let mut signal = 0;
        // SAFETY: as above.
        unsafe {
            libc::sigwait(&ending(), &mut signal);
            end();
            thread::sleep(PATIENCE);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &ending(), std::ptr::null_mut());
        }
        // Signals to the process go to this thread, as the only one that takes them.
        loop {
            thread::park();
        }
    });
    // Better to end without saving than not at all.
    if listening.is_err() {
        // SAFETY: as above.
        unsafe {
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &ending(), std::ptr::null_mut());
        }
    }
}

fn ending() -> libc::sigset_t {
    // SAFETY: `sigemptyset` fills the set.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in ENDING {
            libc::sigaddset(&mut set, signal);
        }
        set
    }
}
