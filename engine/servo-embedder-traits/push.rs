/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: push messages. The browser has the subscriptions, one for each service
//! worker registration, which its scope names. Those of other sites in frames and of private windows
//! have none.

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};

/// <https://w3c.github.io/push-api/#dfn-push-subscription>
#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct PushSubscriptionInfo {
    /// Where the site's server sends messages to.
    pub endpoint: String,
    /// The public key of the site's server, 65 bytes.
    pub server_key: Vec<u8>,
    /// The public key for the messages, 65 bytes.
    pub public_key: Vec<u8>,
    /// 16 bytes that only the site and the browser know.
    pub secret: Vec<u8>,
}

/// What a site wants from the browser.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum PushAct {
    Find,
    /// With the public key of the site's server.
    Subscribe(Vec<u8>),
    Unsubscribe,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum PushAnswer {
    /// The subscription that there is now.
    Subscription(Option<PushSubscriptionInfo>),
    /// To [`PushAct::Unsubscribe`]: whether there was one.
    Ended(bool),
    NotAllowed,
    /// There is a subscription with another key already.
    HasOtherKey,
    /// The push service cannot be reached.
    Failed,
}
