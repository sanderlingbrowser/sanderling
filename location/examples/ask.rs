//! Asks the system once where this computer is, and says only what kind of answer came:
//! `cargo run -p sanderling-location --example ask`. Machines without a location service are good
//! for trying what happens then.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use sanderling_location::{Problem, follow};

const PATIENCE: Duration = Duration::from_secs(20);
const MOMENT: Duration = Duration::from_millis(100);

fn main() {
    let (sender, receiver) = channel();
    let following = follow("sanderling", false, move |news| {
        let _ = sender.send(news);
    });
    let start = Instant::now();
    let news = loop {
        if let Ok(news) = receiver.try_recv() {
            break Some(news);
        }
        if start.elapsed() > PATIENCE {
            break None;
        }
        wait();
    };
    drop(following);
    match news {
        // Logs are no place for it.
        Some(Ok(_)) => println!("location: there is one"),
        Some(Err(Problem::Denied)) => println!("location: not allowed"),
        Some(Err(Problem::Missing)) => println!("location: no service"),
        Some(Err(Problem::Failed(reason))) => println!("location: failed: {reason}"),
        None => println!("location: no answer"),
    }
}

/// Core Location calls back only while the loop of the main thread runs.
#[cfg(target_os = "macos")]
fn wait() {
    use objc2_foundation::{NSDate, NSRunLoop};
    let end = NSDate::dateWithTimeIntervalSinceNow(MOMENT.as_secs_f64());
    NSRunLoop::currentRunLoop().runUntilDate(&end);
    // Without anything to wait for, it returns at once.
    std::thread::sleep(MOMENT);
}

#[cfg(not(target_os = "macos"))]
fn wait() {
    std::thread::sleep(MOMENT);
}
