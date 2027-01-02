//! A made up place for tests, if `SANDERLING_PRETEND_POSITION` has one, such as `52.5,13.4`. It goes
//! a little to the north twice a second. `denied` is a system that says no.

use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::Duration;

use crate::{OnNews, Position, Problem};

const STEP: Duration = Duration::from_millis(500);

/// Ends the thread when it goes.
pub struct Running {
    _sender: Sender<()>,
}

pub fn wanted() -> Option<String> {
    std::env::var("SANDERLING_PRETEND_POSITION").ok()
}

fn place(text: &str) -> Option<Position> {
    let (latitude, longitude) = text.split_once(',')?;
    Some(Position {
        latitude: latitude.trim().parse().ok()?,
        longitude: longitude.trim().parse().ok()?,
        accuracy: 25.0,
        altitude: None,
        altitude_accuracy: None,
        heading: None,
        speed: None,
    })
}

pub fn follow(wanted: &str, on_news: OnNews) -> Running {
    let (_sender, receiver) = channel();
    let first = place(wanted);
    thread::spawn(move || {
        let Some(mut position) = first else {
            return on_news(Err(Problem::Denied));
        };
        loop {
            on_news(Ok(position));
            position.latitude += 0.001;
            if receiver.recv_timeout(STEP) != Err(RecvTimeoutError::Timeout) {
                return;
            }
        }
    });
    Running { _sender }
}
