//! Windows: its location service.

use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::Duration;

use windows::Devices::Geolocation::{
    Geocoordinate, GeolocationAccessStatus, Geolocator, PositionAccuracy, PositionChangedEventArgs,
    PositionStatus, StatusChangedEventArgs,
};
use windows::Foundation::{IReference, TypedEventHandler};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{Error, Ref};

use crate::{OnNews, Position, Problem};

/// How often to look whether the first answer has come.
const MOMENT: Duration = Duration::from_millis(100);
/// `AsyncStatus`, whose type the package does not name.
const STARTED: i32 = 0;

/// The thread ends when this goes.
pub struct Running {
    _sender: Sender<()>,
}

pub fn follow(_: &str, is_precise: bool, on_news: OnNews) -> Running {
    let (_sender, receiver) = channel::<()>();
    thread::spawn(move || {
        // SAFETY: undone below, on a thread that nothing else uses.
        let has_com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let on_news: Arc<OnNews> = Arc::new(on_news);
        let result = run(is_precise, &on_news, |patience| match patience {
            Some(patience) => receiver.recv_timeout(patience) == Err(RecvTimeoutError::Timeout),
            None => receiver.recv().is_ok(),
        });
        if let Err(problem) = result {
            on_news(Err(problem));
        }
        if has_com {
            // SAFETY: see above. Nothing of it is left.
            unsafe { CoUninitialize() };
        }
    });
    Running { _sender }
}

/// `goes_on` waits for a while, or for ever, and returns whether anybody still wants to know.
fn run(
    is_precise: bool,
    on_news: &Arc<OnNews>,
    goes_on: impl Fn(Option<Duration>) -> bool,
) -> Result<(), Problem> {
    // Newer versions of Windows ask the user here.
    let asked = Geolocator::RequestAccessAsync().map_err(problem)?;
    while asked.Status().map_err(problem)?.0 == STARTED {
        if !goes_on(Some(MOMENT)) {
            let _ = asked.Cancel();
            return Ok(());
        }
    }
    match asked.GetResults().map_err(problem)? {
        GeolocationAccessStatus::Denied => return Err(Problem::Denied),
        // `Unspecified` can still work.
        _ => {}
    }
    let locator = Geolocator::new().map_err(problem)?;
    let accuracy = if is_precise { PositionAccuracy::High } else { PositionAccuracy::Default };
    locator.SetDesiredAccuracy(accuracy).map_err(problem)?;
    let _ = locator.SetReportInterval(1000);

    let news = on_news.clone();
    let on_status = TypedEventHandler::new(move |_, args: Ref<StatusChangedEventArgs>| {
        if let Some(args) = args.as_ref() {
            match args.Status()? {
                PositionStatus::Disabled => news(Err(Problem::Denied)),
                PositionStatus::NotAvailable => news(Err(Problem::Missing)),
                _ => {}
            }
        }
        Ok(())
    });
    let on_status = locator.StatusChanged(&on_status).map_err(problem)?;
    let news = on_news.clone();
    let on_position = TypedEventHandler::new(move |_, args: Ref<PositionChangedEventArgs>| {
        if let Some(args) = args.as_ref() {
            news(Ok(read(&args.Position()?.Coordinate()?)?));
        }
        Ok(())
    });
    let on_position = locator.PositionChanged(&on_position).map_err(problem)?;

    // A computer that stands still may have no news for long.
    let first = locator.GetGeopositionAsync().map_err(problem)?;
    let mut result = Ok(());
    loop {
        match first.Status().map(|status| status.0) {
            Ok(STARTED) if goes_on(Some(MOMENT)) => continue,
            Ok(STARTED) => {
                let _ = first.Cancel();
            }
            _ => {
                let position = first.GetResults().and_then(|found| read(&found.Coordinate()?));
                match position {
                    Ok(position) => on_news(Ok(position)),
                    Err(error) => result = Err(problem(error)),
                }
                if result.is_ok() {
                    goes_on(None);
                }
            }
        }
        break;
    }
    let _ = locator.RemovePositionChanged(on_position);
    let _ = locator.RemoveStatusChanged(on_status);
    result
}

fn read(found: &Geocoordinate) -> windows::core::Result<Position> {
    // An error stands for what is not known.
    let number = |value: windows::core::Result<IReference<f64>>| value.and_then(|it| it.Value()).ok();
    let place = found.Point()?.Position()?;
    let altitude_accuracy = number(found.AltitudeAccuracy());
    Ok(Position {
        latitude: place.Latitude,
        longitude: place.Longitude,
        accuracy: found.Accuracy()?,
        // It is 0 if it is not known.
        altitude: altitude_accuracy.map(|_| place.Altitude),
        altitude_accuracy,
        heading: number(found.Heading()),
        speed: number(found.Speed()),
    })
}

fn problem(error: Error) -> Problem {
    match error.code() {
        E_ACCESSDENIED => Problem::Denied,
        code => Problem::Failed(format!("{} ({:#010x})", code.message(), code.0)),
    }
}
