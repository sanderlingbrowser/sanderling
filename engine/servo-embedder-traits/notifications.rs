/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Changed for Sanderling: the notifications of websites.
//!
//! <https://notifications.spec.whatwg.org/>

use std::sync::Arc;

use malloc_size_of_derive::MallocSizeOf;
pub use pixels::SharedRasterImage;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericCallback;
use servo_url::{ImmutableOrigin, ServoUrl};
use uuid::Uuid;

/// How many actions a notification can have. Windows, macOS and Linux have room for these.
pub const MOST_NOTIFICATION_ACTIONS: usize = 2;

/// Random, so that no page can name the notifications of others.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct NotificationId(u128);

impl NotificationId {
    #[expect(clippy::new_without_default, reason = "Each one is another")]
    pub fn new() -> Self {
        Self(Uuid::new_v4().as_u128())
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum NotificationTextDirection {
    #[default]
    Auto,
    LeftToRight,
    RightToLeft,
}

/// What a page has said about a notification.
#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct NotificationInfo {
    pub id: NotificationId,
    pub title: String,
    pub body: String,
    /// One with the same tag, of the same origin, takes the place of the one before.
    pub tag: String,
    /// The language of the texts, as in [RFC 5646](https://datatracker.ietf.org/doc/html/rfc5646).
    pub language: String,
    pub direction: NotificationTextDirection,
    /// Whether it is to stay until the user has done something about it.
    pub require_interaction: bool,
    /// Whether it makes a sound again when it takes the place of another one.
    pub renotify: bool,
    /// `None` leaves it to the system.
    pub silent: Option<bool>,
    pub vibration: Vec<u32>,
    /// In milliseconds since 1970.
    pub timestamp: u64,
    pub icon_url: Option<ServoUrl>,
    /// For systems with little room. It is not loaded.
    pub badge_url: Option<ServoUrl>,
    pub image_url: Option<ServoUrl>,
    /// Only notifications of service workers have them.
    pub actions: Vec<NotificationAction>,
}

#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct NotificationAction {
    /// What the site calls it.
    pub name: String,
    /// What the user sees.
    pub title: String,
    /// It is not loaded.
    pub icon_url: Option<ServoUrl>,
}

/// A notification that a page or a service worker wants to show. Whoever shows it has to find out
/// whether the user allows this to the site.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Notification {
    pub info: NotificationInfo,
    /// Who shows it. A page's process can only name one of its own.
    pub origin: ImmutableOrigin,
    pub icon: Option<Arc<SharedRasterImage>>,
    pub image: Option<Arc<SharedRasterImage>>,
    /// Gets everything that happens to it, [`NotificationEvent::Shown`] or
    /// [`NotificationEvent::Refused`] first.
    pub events: GenericCallback<NotificationEvent>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum NotificationEvent {
    Shown,
    /// The user has not allowed it. Nothing comes after this.
    Refused,
    /// With the number of the action, if the user has chosen one. The notification can still be
    /// there.
    Clicked(Option<usize>),
    /// It is gone. Nothing comes after this.
    Closed {
        /// Whether the user has put it away without a click.
        by_user: bool,
    },
}
