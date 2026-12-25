/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the fonts of the computer, for a process that cannot open their files. The font
//! service in the browser's process gives them to it.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use servo_base::generic_channel;
use webrender_api::FontVariation;

use crate::{
    FontDataAndIndex, LocalFontIdentifier, SystemFontServiceMessage, SystemFontServiceProxySender,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LocalFontData {
    pub font: FontDataAndIndex,
    /// On Windows, what makes this one of the named fonts in a variable font.
    pub variations: Vec<FontVariation>,
}

struct Fonts {
    service: SystemFontServiceProxySender,
    /// What the service has answered. Fonts of the same file share its memory.
    known: HashMap<LocalFontIdentifier, Option<LocalFontData>>,
}

static FONTS: OnceLock<Mutex<Fonts>> = OnceLock::new();

/// From now on, this process gets all fonts from the service.
pub fn get_from(service: SystemFontServiceProxySender) {
    _ = FONTS.set(Mutex::new(Fonts {
        service,
        known: HashMap::new(),
    }));
}

/// `None` if this process opens the files itself, and `Some(None)` if there is no such font.
pub fn get(identifier: &LocalFontIdentifier) -> Option<Option<LocalFontData>> {
    let mut fonts = FONTS
        .get()?
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(data) = fonts.known.get(identifier) {
        return Some(data.clone());
    }
    let data = generic_channel::channel().and_then(|(sender, receiver)| {
        let message = SystemFontServiceMessage::GetFontData(identifier.clone(), sender);
        fonts.service.0.send(message).ok()?;
        receiver.recv().ok()?
    });
    fonts.known.insert(identifier.clone(), data.clone());
    Some(data)
}
