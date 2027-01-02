//! Where this computer is. Only the system's own service is asked: GeoClue on Linux, Windows'
//! location service, and Core Location on macOS. Whoever uses this has to ask the user first.

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod system;
#[cfg(windows)]
#[path = "windows.rs"]
mod system;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
#[path = "none.rs"]
mod system;

mod pretend;

/// Lengths are in meters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    /// Degrees to the north.
    pub latitude: f64,
    /// Degrees to the east.
    pub longitude: f64,
    /// How far off it can be.
    pub accuracy: f64,
    pub altitude: Option<f64>,
    pub altitude_accuracy: Option<f64>,
    /// Degrees from the north, to the right.
    pub heading: Option<f64>,
    /// In a second.
    pub speed: Option<f64>,
}

impl Position {
    /// Takes out what makes no sense. None if nothing is left.
    fn checked(self) -> Option<Self> {
        let is_length = |value: &f64| value.is_finite() && *value >= 0.0;
        let is_place = self.latitude.abs() <= 90.0 && self.longitude.abs() <= 180.0;
        let altitude = self.altitude.filter(|altitude| altitude.is_finite());
        (is_place && is_length(&self.accuracy)).then(|| Self {
            altitude,
            altitude_accuracy: self.altitude_accuracy.filter(is_length).filter(|_| altitude.is_some()),
            heading: self.heading.filter(|heading| (0.0..=360.0).contains(heading)),
            speed: self.speed.filter(is_length),
            ..self
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    /// The system's settings do not let this program know.
    Denied,
    /// The system has no service for it.
    Missing,
    Failed(String),
}

pub type News = Result<Position, Problem>;
type OnNews = Box<dyn Fn(News) + Send + Sync>;

/// The system tells where the computer is for as long as this exists.
#[must_use]
pub struct Following(#[allow(dead_code)] Running);

enum Running {
    #[allow(dead_code)]
    System(system::Running),
    #[allow(dead_code)]
    Pretend(pretend::Running),
}

/// Has the system tell where the computer is, now and whenever that changes. `app` is the name of
/// this program's desktop entry, which Linux wants to know. The news come on any thread. After a
/// problem there are no more.
///
/// On macOS this has to be called on the main thread, and the system asks the user the first time.
pub fn follow(app: &str, is_precise: bool, on_news: impl Fn(News) + Send + Sync + 'static) -> Following {
    let on_news: OnNews = Box::new(move |news: News| match news.map(Position::checked) {
        Ok(Some(position)) => on_news(Ok(position)),
        Ok(None) => {}
        Err(problem) => on_news(Err(problem)),
    });
    Following(match pretend::wanted() {
        Some(wanted) => Running::Pretend(pretend::follow(&wanted, on_news)),
        None => Running::System(system::follow(app, is_precise, on_news)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonsense_is_left_out() {
        let position = Position {
            latitude: 52.5,
            longitude: 13.4,
            accuracy: 30.0,
            altitude: Some(f64::NAN),
            altitude_accuracy: Some(2.0),
            heading: Some(-1.0),
            speed: Some(-1.0),
        };
        let checked = position.checked().unwrap();
        assert_eq!((checked.altitude, checked.altitude_accuracy), (None, None));
        assert_eq!((checked.heading, checked.speed), (None, None));
        assert_eq!(Position { latitude: 91.0, ..position }.checked(), None);
        assert_eq!(Position { longitude: f64::INFINITY, ..position }.checked(), None);
        assert_eq!(Position { accuracy: -1.0, ..position }.checked(), None);
    }
}
