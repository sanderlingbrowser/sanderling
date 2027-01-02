//! Goes through the questions: which device, the PIN, a touch, which account.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use sanderling_passkeys::{
    Answer, AnswerKind, Create, Device, Kind, Known, Need, Refusal, Request,
};

use crate::crypto::{self, Key as Hash};
use crate::ctap::{self, Info, Made, Proof, Purpose, Token, Trouble};
use crate::hid::{Key, Watcher};
use crate::own::{Checked, Passkey, SHORTEST_PIN, Store, Unusable};
use crate::person::Person;
use crate::phone::{Code, NoRadio, Phone, Wish};
use crate::{Icon, Outside, Plugged, Reply, Step, Verified, u2f};

const BETWEEN_LOOKS: Duration = Duration::from_millis(250);
/// For a key that was pulled out a moment ago.
const AFTER_TROUBLE: Duration = Duration::from_millis(500);
const LISTEN: Duration = Duration::from_millis(200);
/// The end of a name says whose it is, so that is what has to show.
const LONGEST_SITE: usize = 40;
const LONGEST_NAME: usize = 60;
/// Of a PIN, in bytes. So do keys.
const LONGEST_PIN: usize = 63;
const FINGER_TRIES: usize = 3;

struct Flow<'a> {
    person: &'a Person,
    outside: &'a dyn Outside,
    request: &'a Request,
    client_data: Vec<u8>,
    hash: Hash,
    title: String,
    /// Whether there is a choice of devices to go back to.
    can_go_back: bool,
}

#[derive(Clone)]
enum Way {
    New,
    Own(Box<Passkey>),
    Key,
    Phone,
}

pub fn run(
    person: &Person,
    outside: &dyn Outside,
    request: &Request,
    origin: &str,
) -> Result<Answer, Refusal> {
    let client_data = request.client_data(origin);
    let site = shown_site(&request.site);
    let mut flow = Flow {
        person,
        outside,
        request,
        hash: crypto::sha256(&[&client_data]),
        client_data,
        title: match &request.kind {
            Kind::Create(_) => format!("Create a passkey for {site}"),
            Kind::Use { .. } => format!("Use a passkey for {site}"),
        },
        can_go_back: false,
    };
    flow.run().map_err(|trouble| match trouble {
        Trouble::Status(ctap::EXCLUDED) => Refusal::InvalidState,
        Trouble::Status(ctap::NO_SUCH_ALGORITHM) => Refusal::NotSupported,
        // The page must not know more, such as that there is no passkey.
        _ => Refusal::NotAllowed,
    })
}

fn shown_site(site: &str) -> String {
    match site.char_indices().rev().nth(LONGEST_SITE) {
        Some((start, letter)) => format!("…{}", &site[start + letter.len_utf8()..]),
        None => site.to_owned(),
    }
}

/// Names come from sites. Nothing in them may move other text around.
fn shown_name(name: &str) -> String {
    let is_shown = |letter: &char| {
        !letter.is_control()
            && !matches!(letter, '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
    };
    name.chars().filter(is_shown).take(LONGEST_NAME).collect()
}

impl Flow<'_> {
    fn step(&self, text: &str) -> Step {
        Step {
            title: self.title.clone(),
            text: text.into(),
            can_go_back: self.can_go_back,
            ..Step::default()
        }
    }

    /// Says what went wrong, and starts again if the person wants to.
    fn stop<T>(&self, text: &str) -> Result<T, Trouble> {
        self.person.ask(Step {
            confirm: Some("Try again"),
            can_go_back: false,
            ..self.step(text)
        })?;
        Err(Trouble::Back)
    }

    /// Says what the page will hear too.
    fn end<T>(&self, text: &str, trouble: Trouble) -> Result<T, Trouble> {
        self.person.ask(Step {
            confirm: Some("Close"),
            can_go_back: false,
            ..self.step(text)
        })?;
        Err(trouble)
    }

    fn run(&mut self) -> Result<Answer, Trouble> {
        let store = self.outside.file().and_then(|file| Store::open(&file));
        let (ways, text) = self.ways(store.as_ref());
        self.can_go_back = ways.len() > 1;
        loop {
            let way = match &*ways {
                [] => {
                    return self.end(
                        "There is no device here that could do it.",
                        Trouble::Cancelled,
                    );
                }
                [only] => only.clone(),
                ways => {
                    let rows = ways.iter().map(|way| self.row(way)).collect();
                    let step = Step {
                        rows,
                        can_go_back: false,
                        ..self.step(&text)
                    };
                    match self.person.ask(step)? {
                        Reply::Row(row) if row < ways.len() => ways[row].clone(),
                        _ => continue,
                    }
                }
            };
            let answer = match (&way, &store) {
                (Way::New, Some(store)) => self.make_here(store),
                (Way::Own(passkey), Some(store)) => self.use_here(store, passkey),
                (Way::Phone, _) => self.ask_phone(),
                _ => self.ask_key(),
            };
            match answer {
                Err(Trouble::Back) => {}
                answer => return answer,
            }
        }
    }

    fn ways(&self, store: Option<&Store>) -> (Vec<Way>, String) {
        let mut ways = Vec::new();
        match &self.request.kind {
            Kind::Create(create) => {
                if store.is_some() && create.device != Device::Other && Store::fits(create) {
                    ways.push(Way::New);
                }
                if create.device != Device::Own {
                    ways.extend([Way::Phone, Way::Key]);
                }
                let name = shown_name(match &*create.user_name {
                    "" => &create.display_name,
                    name => name,
                });
                (
                    ways,
                    format!("Where should the passkey for “{name}” be kept?"),
                )
            }
            Kind::Use { allowed, .. } => {
                let own = store.map_or(Vec::new(), |store| store.find(&self.request.site, allowed));
                ways.extend(own.into_iter().map(|own| Way::Own(Box::new(own))));
                let is_only_on_keys = |known: &Known| {
                    let transports = &known.transports;
                    !transports.is_empty()
                        && (transports.iter()).all(|way| ["usb", "nfc", "ble"].contains(&&**way))
                };
                if allowed.is_empty() || !allowed.iter().all(is_only_on_keys) {
                    ways.push(Way::Phone);
                }
                ways.push(Way::Key);
                (ways, "Where is your passkey?".into())
            }
        }
    }

    fn row(&self, way: &Way) -> (Icon, String) {
        match way {
            Way::New => (Icon::Computer, "This computer".into()),
            Way::Own(own) => {
                let name = shown_name(own.name());
                (Icon::Computer, format!("{name} (on this computer)"))
            }
            Way::Key => (Icon::Key, "Security key".into()),
            Way::Phone => (Icon::Phone, "Phone or tablet".into()),
        }
    }

    fn answer(
        &self,
        id: Vec<u8>,
        authenticator_data: Vec<u8>,
        is_own_device: bool,
        kind: AnswerKind,
    ) -> Answer {
        Answer {
            id,
            client_data: self.client_data.clone(),
            authenticator_data,
            is_own_device: Some(is_own_device),
            kind,
        }
    }

    // On this computer

    /// Returns whether the person has shown who they are.
    fn verify_here(&self, store: &Store, reason: &str) -> Result<bool, Trouble> {
        // Who uses a passkey on this computer has clicked on it at least.
        if self.request.verification == Need::Discouraged && store.has_pin() {
            return Ok(false);
        }
        self.person
            .show(self.step("Show your computer that it is you."));
        let is_cancelled = || self.person.check().is_err();
        match self.outside.verify(reason, &is_cancelled) {
            Verified::Yes => return Ok(true),
            Verified::No => {
                self.person.check()?;
                return self.stop("Your computer could not tell that it is you.");
            }
            Verified::Unable => {}
        }
        if !store.has_pin() {
            let text = "Choose a PIN for the passkeys on this computer. Sanderling asks for it when you use one.";
            let pin = self.new_pin(text, SHORTEST_PIN)?;
            return match store.set_pin(&pin) {
                Ok(()) => Ok(true),
                Err(Unusable) => self.stop(NOT_SAVED),
            };
        }
        let mut text = "Type your PIN for the passkeys on this computer.".to_owned();
        loop {
            if store.tries_left() == 0 {
                return self.stop(
                    "The PIN was wrong too often. Passkeys on this computer no longer work. \
                     You can remove them in the settings, under Privacy and security.",
                );
            }
            let pin = self.pin(&text)?;
            self.person.show(self.step("Checking the PIN…"));
            match store.check_pin(&pin) {
                Ok(Checked::Right) => return Ok(true),
                Ok(Checked::Wrong { tries_left }) => text = wrong_pin(Some(tries_left)),
                Err(Unusable) => return self.stop(NOT_SAVED),
            }
        }
    }

    fn make_here(&self, store: &Store) -> Result<Answer, Trouble> {
        let Kind::Create(create) = &self.request.kind else {
            return Err(Trouble::Strange);
        };
        let site = &self.request.site;
        if !create.excluded.is_empty() && !store.find(site, &create.excluded).is_empty() {
            return self.end(
                "This computer has a passkey for this account already.",
                Trouble::Status(ctap::EXCLUDED),
            );
        }
        let reason = format!("create a passkey for {}", shown_site(site));
        let is_known = self.verify_here(store, &reason)?;
        let Ok((id, data)) = store.make(site, create, is_known) else {
            return self.stop(NOT_SAVED);
        };
        let made = Made::new(data.clone(), "none", crate::cbor::Value::Map(Vec::new()));
        let kind = AnswerKind::Created {
            attestation: made.attestation(false),
            transports: vec!["internal".into()],
            is_discoverable: Some(true),
        };
        Ok(self.answer(id, data, true, kind))
    }

    fn use_here(&self, store: &Store, passkey: &Passkey) -> Result<Answer, Trouble> {
        let reason = format!("sign in to {}", shown_site(&self.request.site));
        let is_known = self.verify_here(store, &reason)?;
        let used = passkey
            .sign(&self.hash, is_known)
            .map_err(|_| Trouble::Strange)?;
        let kind = AnswerKind::Used {
            signature: used.signature,
            user_id: Some(used.user),
            is_for_app_id: false,
        };
        Ok(self.answer(passkey.id.clone(), used.data, true, kind))
    }

    // PINs

    fn pin(&self, text: &str) -> Result<String, Trouble> {
        loop {
            let step = Step {
                has_field: true,
                confirm: Some("Continue"),
                ..self.step(text)
            };
            match self.person.ask(step)? {
                Reply::Typed(pin) if !pin.is_empty() && pin.len() <= LONGEST_PIN => return Ok(pin),
                _ => {}
            }
        }
    }

    fn new_pin(&self, text: &str, shortest: usize) -> Result<String, Trouble> {
        let mut ask = text.to_owned();
        loop {
            let pin = self.pin(&ask)?;
            if pin.chars().count() < shortest {
                ask = format!("The PIN needs at least {shortest} characters.");
                continue;
            }
            if self.pin("Type the same PIN again.")? == pin {
                return Ok(pin);
            }
            ask = "Those were two different PINs. Choose one and type it twice.".into();
        }
    }

    // Security keys

    fn ask_key(&self) -> Result<Answer, Trouble> {
        loop {
            let mut key = self.plugged_key()?;
            let answer = match key.knows_cbor {
                true => self.ask_open_key(&mut key),
                false => self.ask_old_key(&mut key),
            };
            let Err(trouble) = answer else {
                return answer;
            };
            return match trouble {
                Trouble::Gone => {
                    self.person.pause(AFTER_TROUBLE)?;
                    continue;
                }
                Trouble::Status(ctap::EXCLUDED) => self.end(
                    "This security key has a passkey for this account already.",
                    trouble,
                ),
                Trouble::Status(ctap::NO_SUCH_ALGORITHM) => self.end(
                    "This security key can't make the kind of passkey that the site wants.",
                    trouble,
                ),
                Trouble::Status(ctap::FULL) => {
                    self.stop("There is no room for another passkey on this security key.")
                }
                Trouble::Status(ctap::NONE_THERE) => self.stop(NO_PASSKEY_ON_KEY),
                Trouble::Status(ctap::ACTION_TIMEOUT | 0x05) => {
                    self.stop("Nobody touched the security key.")
                }
                Trouble::Status(ctap::DENIED | ctap::NOT_ALLOWED) => {
                    self.stop("The security key has refused.")
                }
                Trouble::Status(status) => {
                    log::warn!("security key: status {status:#04x}");
                    self.stop("That did not work with this security key.")
                }
                Trouble::Strange => self.stop("That did not work with this security key."),
                trouble => Err(trouble),
            };
        }
    }

    /// Waits for a key, and for a touch of one of them if there are several.
    fn plugged_key(&self) -> Result<Key<'_>, Trouble> {
        loop {
            let mut wires = Vec::new();
            let mut is_forbidden = false;
            let mut is_shut = false;
            for plugged in self.outside.keys() {
                match plugged {
                    Plugged::Key(wire) => wires.push(wire),
                    Plugged::Forbidden => is_forbidden = true,
                    Plugged::Shut => is_shut = true,
                }
            }
            match wires.len() {
                0 if is_shut => self.person.show(self.step(
                    "This Flatpak has no access to security keys. Flatseal can change that, with \"All devices\".",
                )),
                0 if is_forbidden => self.person.show(self.step(
                    "Your system does not let Sanderling use this security key. \
                     On Linux, a package such as libu2f-udev or libfido2 can change that.",
                )),
                0 => self.person.show(self.step("Plug in your security key.")),
                1 => match Key::open(wires.remove(0), self.person) {
                    Ok(key) => return Ok(key),
                    Err(Trouble::Gone) => {}
                    Err(trouble) => return Err(trouble),
                },
                _ => {
                    self.person
                        .show(self.step("Touch the security key that you want to use."));
                    if let Some(key) = self.touched_key(wires)? {
                        return Ok(key);
                    }
                }
            }
            self.person.pause(BETWEEN_LOOKS)?;
        }
    }

    /// All of them blink, and the first that is touched counts.
    fn touched_key(&self, wires: Vec<Box<dyn crate::Wire>>) -> Result<Option<Key<'_>>, Trouble> {
        struct Race<'a> {
            person: &'a Person,
            is_over: &'a AtomicBool,
        }
        impl Watcher for Race<'_> {
            fn check(&self) -> Result<(), Trouble> {
                match self.is_over.load(Ordering::SeqCst) {
                    true => Err(Trouble::Cancelled),
                    false => self.person.check(),
                }
            }
            fn needs_touch(&self) {}
        }
        let is_over = AtomicBool::new(false);
        let race = Race {
            person: self.person,
            is_over: &is_over,
        };
        let (sender, touched) = channel();
        thread::scope(|scope| {
            for wire in wires {
                let (race, sender, person) = (&race, sender.clone(), self.person);
                scope.spawn(move || {
                    let mut key = Key::open(wire, race)?;
                    match key.knows_cbor {
                        true => {
                            let info = ctap::info(&mut key)?;
                            ctap::select(&mut key, &info)?;
                        }
                        false => u2f::select(&mut key)?,
                    }
                    if !race.is_over.swap(true, Ordering::SeqCst) {
                        let _ = sender.send(key.watched_by(person));
                    }
                    Ok::<_, Trouble>(())
                });
            }
        });
        drop(sender);
        self.person.check()?;
        Ok(touched.recv().ok())
    }

    /// Whether the key has to find out who uses it, as far as it can.
    fn needs_proof(&self, info: &Info) -> bool {
        if self.request.verification == Need::Required || info.always_verifies {
            return true;
        }
        if !info.can_verify() {
            return false;
        }
        match &self.request.kind {
            Kind::Create(create) => {
                self.request.verification == Need::Preferred
                    || ctap::wants_discoverable(info, create)
                    || !info.makes_unverified
            }
            Kind::Use { .. } => self.request.verification == Need::Preferred,
        }
    }

    /// Returns a token, or whether the key looks at a finger by itself.
    fn prove(&self, key: &mut Key, info: &Info) -> Result<(Option<Token>, bool), Trouble> {
        if !self.needs_proof(info) {
            return Ok((None, false));
        }
        let purpose = Purpose {
            site: &self.request.site,
            makes: matches!(self.request.kind, Kind::Create(_)),
        };
        if info.finger == Some(true) {
            let Some(protocol) = info.protocol.filter(|_| info.has_tokens) else {
                return Ok((None, true));
            };
            for attempt in 0..FINGER_TRIES {
                self.person.show(self.step(match attempt {
                    0 => "Touch the fingerprint sensor of your security key.",
                    _ => "That finger was not recognized. Touch the sensor again.",
                }));
                match ctap::token(key, info, protocol, None, &purpose) {
                    Ok(token) => return Ok((Some(token), false)),
                    Err(Trouble::Status(ctap::FINGER_WRONG)) => {}
                    Err(Trouble::Status(ctap::FINGER_BLOCKED)) => break,
                    Err(trouble) => return Err(trouble),
                }
            }
        }
        let (Some(has_pin), Some(protocol)) = (info.pin, info.protocol) else {
            return self.stop(
                "The site wants to be sure that it is you, and this security key can't tell.",
            );
        };
        let mut new_pin = None;
        if !has_pin {
            let text = "The site wants to be sure that it is you. Choose a PIN for your security key. You will need it with this key from now on.";
            let pin = self.new_pin(text, info.shortest_pin)?;
            match ctap::set_pin(key, protocol, &pin) {
                Err(Trouble::Status(ctap::PIN_POLICY)) => {
                    return self.stop("The security key does not take this PIN. Try another one.");
                }
                result => result?,
            }
            new_pin = Some(pin);
        }
        let mut text = "Type the PIN of your security key.".to_owned();
        loop {
            let pin = match new_pin.take() {
                Some(pin) => pin,
                None => self.pin(&text)?,
            };
            self.person.show(self.step("Checking the PIN…"));
            match ctap::token(key, info, protocol, Some(&pin), &purpose) {
                Ok(token) => return Ok((Some(token), false)),
                Err(Trouble::Status(ctap::PIN_WRONG)) => {
                    text = wrong_pin(ctap::tries_left(key, protocol));
                }
                Err(Trouble::Status(ctap::PIN_AUTH_BLOCKED | ctap::PIN_AUTH_WRONG)) => {
                    return self.stop(
                        "The PIN was wrong. Pull the security key out and plug it in again.",
                    );
                }
                Err(Trouble::Status(ctap::PIN_BLOCKED)) => {
                    return self.stop("The PIN was wrong too often. This security key has to be reset, which deletes its passkeys.");
                }
                Err(trouble) => return Err(trouble),
            }
        }
    }

    fn ask_open_key(&self, key: &mut Key) -> Result<Answer, Trouble> {
        self.person.show(self.step("Talking to your security key…"));
        let info = ctap::info(key)?;
        let (token, is_inside) = self.prove(key, &info)?;
        let proof = match &token {
            Some(token) => Proof::Token(token),
            None if is_inside => Proof::Inside,
            None => Proof::None,
        };
        let site = &self.request.site;
        match &self.request.kind {
            Kind::Create(create) => {
                if create.discoverable == Need::Required && !info.is_discoverable {
                    return self.stop(
                        "This security key can't keep passkeys. It only works as a second step.",
                    );
                }
                // Keys take only a few at once, so this says which one it is.
                let excluded = ctap::find(key, &info, site, &create.excluded, &proof)?;
                let excluded: Vec<_> = excluded.into_iter().collect();
                let made = ctap::make(key, &info, site, create, &self.hash, &excluded, &proof)?;
                let is_discoverable = ctap::wants_discoverable(&info, create);
                self.made(create, made, &["usb"], Some(is_discoverable))
            }
            Kind::Use { allowed, app_id } => {
                let mut site = &**site;
                let mut found = Vec::new();
                let mut is_for_app_id = false;
                if allowed.is_empty() {
                    if !info.is_discoverable {
                        return Err(Trouble::Status(ctap::NONE_THERE));
                    }
                } else {
                    let mut known = ctap::find(key, &info, site, allowed, &proof)?;
                    if let (None, Some(app_id)) = (known, app_id) {
                        // The token is only for the site, and keys from then need none.
                        site = app_id;
                        is_for_app_id = true;
                        known = ctap::find(key, &info, site, allowed, &Proof::None)?;
                    }
                    found.push(known.ok_or(Trouble::Status(ctap::NONE_THERE))?);
                }
                let proof = if is_for_app_id { Proof::None } else { proof };
                let first = ctap::get(key, site, &self.hash, &found, &proof, true)?;
                let others = ctap::others(key, &first)?;
                let used = self.account(first, others)?;
                let kind = AnswerKind::Used {
                    signature: used.signature,
                    user_id: used.user,
                    is_for_app_id,
                };
                Ok(self.answer(used.id, used.data, false, kind))
            }
        }
    }

    /// Lets the person choose if there are several.
    fn account(&self, first: ctap::Used, others: Vec<ctap::Used>) -> Result<ctap::Used, Trouble> {
        if others.is_empty() {
            return Ok(first);
        }
        let mut all = vec![first];
        all.extend(others);
        let rows = all.iter().map(|used| {
            let name = used.name.as_deref().unwrap_or("No name");
            (Icon::Person, shown_name(name))
        });
        let step = Step {
            rows: rows.collect(),
            ..self.step("Which account do you want to use?")
        };
        loop {
            if let Reply::Row(row) = self.person.ask(step.clone())?
                && row < all.len()
            {
                return Ok(all.swap_remove(row));
            }
        }
    }

    fn made(
        &self,
        create: &Create,
        made: Made,
        transports: &[&str],
        is_discoverable: Option<bool>,
    ) -> Result<Answer, Trouble> {
        let id = made.id().ok_or(Trouble::Strange)?;
        let says_model = ctap::says_model(create) && self.may_say_model()?;
        let kind = AnswerKind::Created {
            attestation: made.attestation(says_model),
            transports: transports.iter().map(|&way| way.into()).collect(),
            is_discoverable,
        };
        Ok(self.answer(id, made.data, false, kind))
    }

    fn may_say_model(&self) -> Result<bool, Trouble> {
        let row = |text: &str| (Icon::None, text.to_owned());
        let reply = self.person.ask(Step {
            rows: vec![row("Tell the site"), row("Don't tell the site")],
            can_go_back: false,
            ..self.step("The site wants to know the maker and model of your device. Companies sometimes need that.")
        })?;
        Ok(reply == Reply::Row(0))
    }

    fn ask_old_key(&self, key: &mut Key) -> Result<Answer, Trouble> {
        self.person.show(self.step("Talking to your security key…"));
        if self.request.verification == Need::Required {
            return self.stop(
                "The site wants to be sure that it is you, and this security key can't tell.",
            );
        }
        let site = &self.request.site;
        match &self.request.kind {
            Kind::Create(create) => {
                if create.discoverable == Need::Required || !create.algorithms.contains(&-7) {
                    return self.stop(
                        "This security key can't keep passkeys. It only works as a second step.",
                    );
                }
                if u2f::find(key, site, &create.excluded)?.is_some() {
                    return Err(Trouble::Status(ctap::EXCLUDED));
                }
                let made = u2f::make(key, site, &self.hash)?;
                self.made(create, made, &["usb"], Some(false))
            }
            Kind::Use { allowed, app_id } => {
                let sites = [Some(&**site), app_id.as_deref()];
                for (index, site) in sites.into_iter().enumerate() {
                    let Some(site) = site else { continue };
                    let Some(id) = u2f::find(key, site, allowed)? else {
                        continue;
                    };
                    let (data, signature) = u2f::get(key, site, &self.hash, id)?;
                    let kind = AnswerKind::Used {
                        signature,
                        user_id: None,
                        is_for_app_id: index == 1,
                    };
                    return Ok(self.answer(id.to_vec(), data, false, kind));
                }
                self.stop(NO_PASSKEY_ON_KEY)
            }
        }
    }

    // Phones

    fn ask_phone(&self) -> Result<Answer, Trouble> {
        let answer = self.ask_near_phone();
        match answer {
            Err(Trouble::Status(ctap::EXCLUDED)) => self.end(
                "Your phone has a passkey for this account already.",
                Trouble::Status(ctap::EXCLUDED),
            ),
            Err(Trouble::Status(ctap::NONE_THERE)) => {
                self.stop("There is no passkey for this site on your phone.")
            }
            Err(trouble @ (Trouble::Status(_) | Trouble::Strange | Trouble::Gone)) => {
                log::info!("phone: {trouble:?}");
                self.stop("That did not work with your phone.")
            }
            answer => answer,
        }
    }

    fn ask_near_phone(&self) -> Result<Answer, Trouble> {
        let wish = match &self.request.kind {
            Kind::Create(create) => Wish::Make {
                is_discoverable: create.discoverable != Need::Discouraged,
            },
            Kind::Use { .. } => Wish::Use,
        };
        let mut radio = match self.outside.radio() {
            Ok(radio) => radio,
            Err(problem) => return self.no_radio(problem),
        };
        let code = Code::new(wish);
        self.person.show(Step {
            code: Some(code.text.clone()),
            ..self.step(
                "Scan this code with the camera of your phone or tablet. Bluetooth has to be on.",
            )
        });
        let place = loop {
            self.person.check()?;
            match radio.listen(LISTEN) {
                Ok(Some(heard)) => {
                    if let Some(place) = code.place(&heard) {
                        break place;
                    }
                }
                Ok(None) => {}
                Err(problem) => return self.no_radio(problem),
            }
        };
        drop(radio);
        self.person.show(self.step("Connecting to your phone…"));
        let Some(tunnel) = self.outside.tunnel(&place.address) else {
            return self.stop("There is no connection to your phone. Both need the internet.");
        };
        let mut phone = Phone::greet(tunnel, &code, &place, self.person)?;
        self.person
            .show(self.step("Go on with the steps on your phone."));

        let info = phone.info.clone();
        // The phone has its own way to find out who uses it.
        let proof =
            match info.finger == Some(true) && self.request.verification != Need::Discouraged {
                true => Proof::Inside,
                false => Proof::None,
            };
        let site = &self.request.site;
        let ids = |known: &[Known]| {
            known
                .iter()
                .map(|known| known.id.clone())
                .collect::<Vec<_>>()
        };
        match &self.request.kind {
            Kind::Create(create) => {
                let excluded = ids(&create.excluded);
                let excluded: Vec<_> = excluded.iter().map(|id| &**id).collect();
                let made = ctap::make(
                    &mut phone, &info, site, create, &self.hash, &excluded, &proof,
                )?;
                let is_discoverable = ctap::wants_discoverable(&info, create);
                self.made(create, made, &["hybrid", "internal"], Some(is_discoverable))
            }
            Kind::Use { allowed, .. } => {
                let allowed = ids(allowed);
                let allowed: Vec<_> = allowed.iter().map(|id| &**id).collect();
                let used = ctap::get(&mut phone, site, &self.hash, &allowed, &proof, true)?;
                let kind = AnswerKind::Used {
                    signature: used.signature,
                    user_id: used.user,
                    is_for_app_id: false,
                };
                Ok(self.answer(used.id, used.data, false, kind))
            }
        }
    }

    fn no_radio<T>(&self, problem: NoRadio) -> Result<T, Trouble> {
        self.stop(match problem {
            NoRadio::Missing => "This computer has no Bluetooth, which finds out whether your phone is near.",
            NoRadio::Off => "Turn Bluetooth on, so that this computer can find your phone.",
            NoRadio::Shut => "This Flatpak has no access to Bluetooth, which finds out whether your phone is near.",
            NoRadio::Forbidden => "Allow Sanderling to use Bluetooth in the settings of your system, so that it can find your phone.",
        })
    }
}

const NOT_SAVED: &str = "The passkeys on this computer can't be read or saved now.";
const NO_PASSKEY_ON_KEY: &str = "There is no passkey for this site on this security key.";

fn wrong_pin(tries_left: Option<u32>) -> String {
    match tries_left {
        Some(1) => "That PIN was wrong. You have one more try.".into(),
        Some(tries) => format!("That PIN was wrong. You have {tries} more tries."),
        None => "That PIN was wrong. Try again.".into(),
    }
}
