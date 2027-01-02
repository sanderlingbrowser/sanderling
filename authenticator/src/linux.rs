//! Security keys through `/dev/hidraw*`, and Bluetooth through BlueZ.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::hid::{Piece, Wire};
use crate::phone::{NoRadio, Radio};
use crate::{Plugged, Verified};

/// How the description of every security key begins: that it is one (usage page 0xF1D0, usage 1).
const IS_KEY: [u8; 5] = [0x06, 0xD0, 0xF1, 0x09, 0x01];

struct Raw(File);

fn is_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

pub fn keys() -> Vec<Plugged> {
    let Ok(all) = fs::read_dir("/sys/class/hidraw") else {
        return Vec::new();
    };
    all.flatten()
        .filter(|entry| {
            let description = fs::read(entry.path().join("device/report_descriptor"));
            description.is_ok_and(|description| description.starts_with(&IS_KEY))
        })
        .filter_map(|entry| {
            let path = Path::new("/dev").join(entry.file_name());
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path);
            match file {
                Ok(file) => Some(Plugged::Key(Box::new(Raw(file)))),
                Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                    Some(Plugged::Forbidden)
                }
                // A Flatpak without the right to devices has none of these files.
                Err(error) if error.kind() == ErrorKind::NotFound && is_flatpak() => {
                    Some(Plugged::Shut)
                }
                // It has just been pulled out.
                Err(error) => {
                    log::info!("security key: {error}");
                    None
                }
            }
        })
        .collect()
}

impl Wire for Raw {
    fn write(&mut self, piece: &Piece) -> io::Result<()> {
        // The number of the report comes first. There is only one.
        let mut report = [0; 65];
        report[1..].copy_from_slice(piece);
        self.0.write_all(&report)
    }

    fn read(&mut self, patience: Duration) -> io::Result<Option<Piece>> {
        let mut wait = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let patience = patience.as_millis().min(1000) as libc::c_int;
        // SAFETY: there is one of them, and the file stays open during the call.
        match unsafe { libc::poll(&mut wait, 1, patience) } {
            0 => return Ok(None),
            1 => {}
            _ => {
                let error = io::Error::last_os_error();
                return match error.kind() {
                    ErrorKind::Interrupted => Ok(None),
                    _ => Err(error),
                };
            }
        }
        let mut piece = [0; 64];
        match self.0.read(&mut piece) {
            Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
            Ok(_) => Ok(Some(piece)),
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// There is no service that every desktop has for this.
pub fn verify(_: &str, _: &dyn Fn() -> bool) -> Verified {
    Verified::Unable
}

// Bluetooth

/// Under which numbers phones say it: that of FIDO, and an older one of Google.
const SERVICES: [&str; 2] = [
    "0000fff9-0000-1000-8000-00805f9b34fb",
    "0000fde2-0000-1000-8000-00805f9b34fb",
];
const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const BETWEEN_LOOKS: Duration = Duration::from_millis(200);

type Properties = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Properties>>;

struct BlueZ {
    bus: Connection,
    adapter: OwnedObjectPath,
    /// What has been heard and not been asked for yet, and what was given out already.
    heard: Vec<Vec<u8>>,
    known: Vec<Vec<u8>>,
}

pub fn radio() -> Result<Box<dyn Radio>, NoRadio> {
    BlueZ::start().map(|radio| Box::new(radio) as Box<dyn Radio>)
}

fn objects(bus: &Connection) -> zbus::Result<Objects> {
    Proxy::new(bus, BLUEZ, "/", "org.freedesktop.DBus.ObjectManager")?
        .call("GetManagedObjects", &())
}

impl BlueZ {
    fn start() -> Result<Self, NoRadio> {
        let missing = |error: zbus::Error| {
            log::info!("Bluetooth: {error}");
            NoRadio::Missing
        };
        let bus = Connection::system().map_err(missing)?;
        let objects = objects(&bus).map_err(|error| match missing(error) {
            _ if is_flatpak() => NoRadio::Shut,
            problem => problem,
        })?;
        let is_on = |properties: &Properties| {
            let is_on = properties
                .get("Powered")
                .map(|value| bool::try_from(value.clone()));
            matches!(is_on, Some(Ok(true)))
        };
        let adapters = objects
            .iter()
            .filter_map(|(path, object)| Some((path, object.get(ADAPTER)?)));
        let mut adapters: Vec<_> = adapters.collect();
        if adapters.is_empty() {
            return Err(NoRadio::Missing);
        }
        adapters.retain(|(_, properties)| is_on(properties));
        let (adapter, _) = adapters.first().ok_or(NoRadio::Off)?;
        let adapter = (*adapter).clone();
        let proxy = Proxy::new(&bus, BLUEZ, adapter.clone(), ADAPTER).map_err(missing)?;
        // It is not told which service, because it then reports nothing at all in some versions.
        let filter = HashMap::from([
            ("Transport", Value::from("le")),
            ("DuplicateData", Value::from(true)),
        ]);
        let started = proxy
            .call::<_, _, ()>("SetDiscoveryFilter", &(filter,))
            .and_then(|()| proxy.call::<_, _, ()>("StartDiscovery", &()));
        if let Err(error) = started {
            log::warn!("Bluetooth: {error}");
            return Err(NoRadio::Forbidden);
        }
        Ok(Self {
            bus,
            adapter,
            heard: Vec::new(),
            known: Vec::new(),
        })
    }

    fn look(&mut self) -> zbus::Result<()> {
        for object in objects(&self.bus)?.into_values() {
            let data = object
                .get(DEVICE)
                .and_then(|device| device.get("ServiceData"));
            let data =
                data.and_then(|data| HashMap::<String, OwnedValue>::try_from(data.clone()).ok());
            for (service, bytes) in data.into_iter().flatten() {
                let Ok(bytes) = Vec::<u8>::try_from(bytes) else {
                    continue;
                };
                if SERVICES.contains(&&*service) && !self.known.contains(&bytes) {
                    self.known.push(bytes.clone());
                    self.heard.push(bytes);
                }
            }
        }
        Ok(())
    }
}

impl Radio for BlueZ {
    fn listen(&mut self, patience: Duration) -> Result<Option<Vec<u8>>, NoRadio> {
        let until = Instant::now() + patience;
        loop {
            if let Some(heard) = self.heard.pop() {
                return Ok(Some(heard));
            }
            self.look().map_err(|_| NoRadio::Off)?;
            if self.heard.is_empty() {
                if Instant::now() >= until {
                    return Ok(None);
                }
                thread::sleep(BETWEEN_LOOKS.min(until.saturating_duration_since(Instant::now())));
            }
        }
    }
}

impl Drop for BlueZ {
    fn drop(&mut self) {
        let proxy = Proxy::new(&self.bus, BLUEZ, self.adapter.clone(), ADAPTER);
        let stopped = proxy.and_then(|proxy| proxy.call::<_, _, ()>("StopDiscovery", &()));
        if let Err(error) = stopped {
            log::info!("Bluetooth: {error}");
        }
    }
}
