//! Screens and windows under Wayland, where only the desktop itself can give them out. Its
//! portal shows a window in which the user picks one.

use std::io;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::bus::{Body, Bus, Message, Place, Reader, Value};
use super::pipewire;
use crate::{OnEnd, OnPicture, Problem, Running, Source, SourceKind, Wish, failed};

pub const ID: &str = "portal";

const TO: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const CAST: Place = Place {
    to: TO,
    path: PATH,
    interface: "org.freedesktop.portal.ScreenCast",
};

/// For the user to pick something.
const FOR_PEOPLE: Duration = Duration::from_secs(300);

pub fn source() -> Source {
    Source {
        id: ID.into(),
        kind: SourceKind::Screen,
        title: "Screen or window".into(),
        preview: None,
        system_asks: true,
    }
}

struct Chosen {
    bus: Bus,
    session: String,
    node: u32,
    kind: Option<SourceKind>,
    remote: OwnedFd,
}

/// Says no in its own way.
enum Answer {
    Yes(Message),
    No,
}

/// Asks something that the portal answers later, with a signal from an object whose name is known
/// before, so that the signal cannot be missed.
fn ask(
    bus: &mut Bus,
    step: u32,
    method: &str,
    signature: &str,
    make: impl FnOnce(&mut Body),
    values: &[(&str, Value)],
) -> io::Result<Answer> {
    let sender = bus.name.trim_start_matches(':').replace('.', "_");
    // Several of these can run in this process, each with a connection of its own.
    let token = format!("sanderling{step}");
    let path = format!("{PATH}/request/{sender}/{token}");
    bus.listen(&path)?;
    let mut body = Body::default();
    make(&mut body);
    let mut all = vec![("handle_token", Value::Text(&token))];
    all.extend(values.iter().map(|(name, value)| {
        let value = match value {
            Value::Text(text) => Value::Text(text),
            Value::Number(number) => Value::Number(*number),
            Value::Bool(value) => Value::Bool(*value),
        };
        (*name, value)
    }));
    body.values(&all);
    bus.call(&CAST, method, signature, body)?;
    let answer = bus.signal(&path, "Response", Some(Instant::now() + FOR_PEOPLE))?;
    match answer.reader().number()? {
        0 => Ok(Answer::Yes(answer)),
        1 => Ok(Answer::No),
        _ => Err(io::Error::other("the portal gave up")),
    }
}

/// After the number that says whether it went well.
fn results(answer: &Message) -> io::Result<Reader<'_>> {
    let mut reader = answer.reader();
    reader.number()?;
    Ok(reader)
}

fn choose(show_cursor: bool) -> io::Result<Option<Chosen>> {
    let mut bus = Bus::connect()?;
    let values = [("session_handle_token", Value::Text("sanderling"))];
    let Answer::Yes(answer) = ask(&mut bus, 1, "CreateSession", "a{sv}", |_| {}, &values)? else {
        return Ok(None);
    };
    let mut session = String::new();
    results(&answer)?.values(|reader, name, kind| {
        // The kind is wrong in the first version, and has stayed so.
        let is_it = name == "session_handle" && matches!(kind, "s" | "o");
        if is_it {
            session = reader.text()?;
        }
        Ok(is_it)
    })?;
    if session.is_empty() {
        return Err(io::Error::other("no session"));
    }
    bus.listen(&session)?;

    // Hidden, or drawn into the picture. Those that can do neither decide by themselves.
    let cursor = if show_cursor { 2 } else { 1 };
    let mut values = vec![
        ("types", Value::Number(1 | 2)),
        ("multiple", Value::Bool(false)),
    ];
    if property(&mut bus, "AvailableCursorModes").is_ok_and(|modes| modes & cursor != 0) {
        values.push(("cursor_mode", Value::Number(cursor)));
    }
    let name = |body: &mut Body| body.text(&session);
    let Answer::Yes(_) = ask(&mut bus, 2, "SelectSources", "oa{sv}", name, &values)? else {
        return Ok(None);
    };
    let name = |body: &mut Body| {
        body.text(&session);
        // Our window, which has no name that we could tell.
        body.text("");
    };
    let Answer::Yes(answer) = ask(&mut bus, 3, "Start", "osa{sv}", name, &[])? else {
        return Ok(None);
    };
    let (node, kind) = stream(&answer)?;

    let mut body = Body::default();
    body.text(&session);
    body.values(&[]);
    bus.call(&CAST, "OpenPipeWireRemote", "oa{sv}", body)?;
    let remote = bus
        .file()
        .ok_or_else(|| io::Error::other("no connection"))?;
    Ok(Some(Chosen {
        bus,
        session,
        node,
        kind,
        remote,
    }))
}

/// Which stream was started.
fn stream(answer: &Message) -> io::Result<(u32, Option<SourceKind>)> {
    let (mut node, mut source) = (None, None);
    results(answer)?.values(|reader, name, kind| {
        let is_it = name == "streams" && kind == "a(ua{sv})";
        if is_it {
            reader.each(8, |reader| {
                reader.align(8)?;
                node = Some(reader.number()?);
                reader.values(|reader, name, kind| {
                    let is_it = name == "source_type" && kind == "u";
                    if is_it {
                        source = match reader.number()? {
                            1 => Some(SourceKind::Screen),
                            2 => Some(SourceKind::Window),
                            _ => None,
                        };
                    }
                    Ok(is_it)
                })
            })?;
        }
        Ok(is_it)
    })?;
    Ok((node.ok_or_else(|| io::Error::other("no stream"))?, source))
}

fn property(bus: &mut Bus, name: &str) -> io::Result<u32> {
    let mut body = Body::default();
    body.text(CAST.interface);
    body.text(name);
    let place = Place {
        interface: "org.freedesktop.DBus.Properties",
        ..CAST
    };
    let answer = bus.call(&place, "Get", "ss", body)?;
    let mut reader = answer.reader();
    if reader.signature()? != "u" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    reader.number()
}

struct Session {
    stream: Option<pipewire::Stream>,
    /// The session ends with the connection.
    bus: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // No picture comes after this.
        self.stream = None;
        let _ = self.bus.shutdown(Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn open(
    wish: Wish,
    show_cursor: bool,
    on_picture: OnPicture,
    on_end: OnEnd,
) -> Result<(Option<SourceKind>, Running), Problem> {
    let chosen = choose(show_cursor).map_err(|error| failed(format!("portal: {error}")))?;
    let Chosen {
        mut bus,
        session,
        node,
        kind,
        remote,
    } = chosen.ok_or(Problem::Denied)?;
    // The desktop says that it is over in one of two ways, or in both.
    let on_end = Arc::new(Mutex::new(Some(on_end)));
    let is_on = on_end.clone();
    let mut on_picture = on_picture;
    let on_picture = Box::new(move |picture| {
        let is_on = is_on
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        if is_on {
            on_picture(picture);
        }
    });
    let end = move || {
        let on_end = on_end.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(on_end) = on_end {
            on_end(Problem::NotFound);
        }
    };
    let stream = pipewire::Stream::open(remote, node, wish, on_picture, Box::new(end.clone()))?;
    let mut session_ends = Session {
        stream: Some(stream),
        bus: bus.stream().map_err(failed)?,
        thread: None,
    };
    let thread = std::thread::Builder::new()
        .name("Portal".into())
        .spawn(move || {
            // Fails when the connection is shut down, which is no news.
            if bus.signal(&session, "Closed", None).is_ok() {
                end();
            }
        })
        .map_err(failed)?;
    session_ends.thread = Some(thread);
    Ok((kind, Box::new(session_ends)))
}
