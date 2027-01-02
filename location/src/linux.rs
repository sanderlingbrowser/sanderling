//! Linux: GeoClue, over D-Bus. Most desktops have it. What it uses to find the place, and whether
//! the user is asked again, is up to the system.

use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::OwnedObjectPath;
use zbus::Error;

use crate::{OnNews, Position, Problem};

const SERVICE: &str = "org.freedesktop.GeoClue2";
const MANAGER: &str = "/org/freedesktop/GeoClue2/Manager";
/// `GClueAccuracyLevel`.
const STREET: u32 = 6;
const EXACT: u32 = 8;
/// GeoClue has a very low number where it does not know the altitude.
const LOWEST: f64 = -500.0;

/// GeoClue ends what it does for a connection when that closes.
pub struct Running(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    connection: Option<Connection>,
    is_over: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        let connection = {
            let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            state.is_over = true;
            state.connection.take()
        };
        // Saying so takes a moment.
        if let Some(connection) = connection {
            thread::spawn(move || connection.close());
        }
    }
}

pub fn follow(app: &str, is_precise: bool, on_news: OnNews) -> Running {
    let state = Arc::<Mutex<State>>::default();
    let (app, its) = (app.to_owned(), state.clone());
    thread::spawn(move || {
        let result = run(&app, is_precise, &its, &on_news);
        if !its.lock().unwrap_or_else(PoisonError::into_inner).is_over {
            on_news(Err(match result {
                Ok(()) => Problem::Failed("the service has ended".into()),
                Err(error) => problem(&error),
            }));
        }
    });
    Running(state)
}

/// Returns when the connection closes.
fn run(app: &str, is_precise: bool, state: &Mutex<State>, on_news: &OnNews) -> zbus::Result<()> {
    let connection = Connection::system()?;
    {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.is_over {
            return Ok(());
        }
        state.connection = Some(connection.clone());
    }
    let proxy = |path: OwnedObjectPath, interface: &'static str| {
        Proxy::new(&connection, SERVICE, path, interface)
    };
    let manager = proxy(path(MANAGER)?, "org.freedesktop.GeoClue2.Manager")?;
    let client: OwnedObjectPath = manager.call("GetClient", &())?;
    let client = proxy(client, "org.freedesktop.GeoClue2.Client")?;
    client.set_property("DesktopId", app)?;
    client.set_property("RequestedAccuracyLevel", if is_precise { EXACT } else { STREET })?;
    // Before it starts, so that nothing is missed.
    let updates = client.receive_signal("LocationUpdated")?;
    client.call::<_, _, ()>("Start", &())?;
    for update in updates {
        let (_, now): (OwnedObjectPath, OwnedObjectPath) = update.body().deserialize()?;
        // GeoClue may have thrown it away for a newer one.
        if let Ok(position) = read(&proxy(now, "org.freedesktop.GeoClue2.Location")?) {
            on_news(Ok(position));
        }
    }
    Ok(())
}

fn path(path: &'static str) -> zbus::Result<OwnedObjectPath> {
    Ok(OwnedObjectPath::try_from(path)?)
}

fn read(location: &Proxy) -> zbus::Result<Position> {
    let number = |name| location.get_property::<f64>(name);
    Ok(Position {
        latitude: number("Latitude")?,
        longitude: number("Longitude")?,
        accuracy: number("Accuracy")?,
        altitude: number("Altitude").ok().filter(|altitude| *altitude > LOWEST),
        altitude_accuracy: None,
        // Less than nothing if it is not known.
        heading: number("Heading").ok(),
        speed: number("Speed").ok(),
    })
}

fn problem(error: &Error) -> Problem {
    let name = match error {
        Error::MethodError(name, ..) => name.as_str().to_owned(),
        Error::FDO(error) => zbus::DBusError::name(&**error).to_string(),
        // There is no bus for the whole system.
        Error::Connection(..) | Error::InputOutput(_) | Error::Address(_) => return Problem::Missing,
        error => return Problem::Failed(error.to_string()),
    };
    match name.strip_prefix("org.freedesktop.DBus.Error.") {
        Some("AccessDenied" | "AuthFailed") => Problem::Denied,
        Some("ServiceUnknown" | "NameHasNoOwner" | "Spawn.ServiceNotFound") => Problem::Missing,
        _ => Problem::Failed(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use zbus::names::ErrorName;

    use super::*;

    #[test]
    fn problems() {
        let of = |name: &str| {
            let name = ErrorName::try_from(name.to_owned()).unwrap();
            let call = zbus::message::Message::method_call("/", "Start").unwrap().build(&()).unwrap();
            problem(&Error::MethodError(name.into(), None, call))
        };
        assert_eq!(of("org.freedesktop.DBus.Error.AccessDenied"), Problem::Denied);
        assert_eq!(of("org.freedesktop.DBus.Error.ServiceUnknown"), Problem::Missing);
        assert!(matches!(of("org.freedesktop.DBus.Error.Failed"), Problem::Failed(_)));
    }
}
