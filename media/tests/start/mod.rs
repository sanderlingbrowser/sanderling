//! Starts a process with decoders as the browser does (`sandboxing.rs` in the constellation). It is
//! this program again, with a test that does nothing else.

use std::env;

use ipc_channel::ipc::{self, IpcReceiver, IpcSender};
use sanderling_media::{Decoders, Job, serve_decoders};
use servo_base::generic_channel::{self, GenericReceiver};

#[cfg(target_os = "linux")]
pub mod card;
/// Shows what either process warns about.
pub struct Warnings;

impl log::Log for Warnings {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        eprintln!("{}: {}", record.target(), record.args());
    }

    fn flush(&self) {}
}

pub fn show_warnings() {
    if log::set_logger(&Warnings).is_ok() {
        log::set_max_level(log::LevelFilter::Warn);
    }
}

const TOKEN: &str = "SANDERLING_TEST_TOKEN";
const ARGUMENTS: [&str; 4] =
    ["play::start::process_with_decoders", "--exact", "--test-threads=1", "--nocapture"];

type Jobs = GenericReceiver<Job>;

#[cfg(windows)]
pub fn start() -> Option<Decoders> {
    let (jobs, receiver) = generic_channel::channel()?;
    let (link, sender) = ipc::link_to_content_process::<Jobs>().unwrap();
    let end = link.content_end();
    let child = sanderling_sandbox::spawn(
        &env::current_exe().unwrap(),
        &ARGUMENTS,
        &[(TOKEN.into(), (end as usize).to_string().into())],
        &[end],
        sanderling_sandbox::error_output(),
        sanderling_sandbox::Policy::for_decoders(),
        |process| link.serve(process.try_clone()?),
    )
    .unwrap();
    sender.send(receiver).unwrap();
    Some(Decoders { jobs, process: Box::new(child) })
}

#[cfg(windows)]
fn join(token: String) -> IpcReceiver<Jobs> {
    // SAFETY: the other side has made this handle for us.
    unsafe { ipc::join_browser(token.parse::<usize>().unwrap() as *mut _) }.unwrap()
}

#[cfg(unix)]
pub fn start() -> Option<Decoders> {
    let (jobs, receiver) = generic_channel::channel()?;
    let (server, token) = ipc::IpcOneShotServer::<IpcSender<Jobs>>::new().unwrap();
    let program = env::current_exe().unwrap();
    #[cfg(target_os = "macos")]
    let child = sanderling_sandbox::spawn(
        &program,
        &ARGUMENTS,
        &[(TOKEN.into(), token.into())],
        sanderling_sandbox::error_output(),
    )
    .unwrap();
    #[cfg(not(target_os = "macos"))]
    let child = {
        struct Child(std::process::Child);

        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let mut command = std::process::Command::new(program);
        command.args(ARGUMENTS).env(TOKEN, token).stdout(std::process::Stdio::null());
        Child(command.spawn().unwrap())
    };
    let (_, sender) = server.accept().unwrap();
    sender.send(receiver).unwrap();
    Some(Decoders { jobs, process: Box::new(child) })
}

#[cfg(unix)]
fn join(token: String) -> IpcReceiver<Jobs> {
    let (sender, receiver) = ipc::channel().unwrap();
    let browser = IpcSender::<IpcSender<Jobs>>::connect(token).unwrap();
    sanderling_media::prepare_decoders();
    #[cfg(target_os = "linux")]
    let kind = {
        sanderling_sandbox::confine_to_drivers().unwrap();
        match sanderling_media::prepare_card() {
            true => sanderling_sandbox::Kind::DecodersOnCard,
            false => sanderling_sandbox::Kind::Decoders,
        }
    };
    #[cfg(not(target_os = "linux"))]
    let kind = sanderling_sandbox::Kind::Decoders;
    sanderling_sandbox::confine(kind).unwrap();
    browser.send(sender).unwrap();
    receiver
}

/// Does nothing unless it was started by [`start`].
#[test]
fn process_with_decoders() {
    if let Ok(token) = env::var(TOKEN) {
        show_warnings();
        super::use_channels_between_processes();
        serve_decoders(join(token).recv().unwrap());
    }
}
