/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: pages that want to make or use a passkey. Their processes may have been
//! taken over, so what they say is checked here.

use net_traits::pub_domains::{is_pub_domain, reg_suffix};
use sanderling_passkeys::{Answer, Refusal, Request};
use servo_base::generic_channel::GenericCallback;
use servo_url::{Host, ImmutableOrigin, ServoUrl};
use url::Url;

use crate::responders::{AutomaticResponder, ServoErrorSender};

/// A question of a page, which belongs to the site that it names. Without an answer, the page
/// learns that it was not allowed.
pub struct PasskeyRequest {
    request: Request,
    origin: String,
    responder: AutomaticResponder<Result<Answer, Refusal>>,
    error_sender: ServoErrorSender,
}

impl PasskeyRequest {
    /// `address` is that of the page in the tab. Pages of other sites in it cannot ask, because
    /// the person would not see who does.
    pub(crate) fn new(
        request: Request,
        origin: &ImmutableOrigin,
        address: Option<Url>,
        callback: GenericCallback<Result<Answer, Refusal>>,
        error_sender: ServoErrorSender,
    ) -> Option<Self> {
        let shown = address.map(|url| ServoUrl::from_url(url).origin());
        let refusal = if shown.as_ref() != Some(origin) {
            Refusal::NotAllowed
        } else if !may_ask(origin, &request) {
            Refusal::Security
        } else {
            return Some(Self {
                request,
                origin: origin.ascii_serialization().into_owned(),
                responder: AutomaticResponder::new_same_process(
                    Box::new(callback),
                    Err(Refusal::NotAllowed),
                ),
                error_sender,
            });
        };
        let _ = callback.send(Err(refusal));
        None
    }

    pub fn request(&self) -> &Request {
        &self.request
    }

    /// Of the page, as the device signs it.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn answer(mut self, answer: Result<Answer, Refusal>) {
        if let Err(error) = self.responder.send(answer) {
            self.error_sender.raise_response_send_error(error);
        }
    }
}

/// Whether passkeys of the site that `request` names are for pages of `origin`.
fn may_ask(origin: &ImmutableOrigin, request: &Request) -> bool {
    let ImmutableOrigin::Tuple(scheme, Host::Domain(host), _) = origin else {
        return false;
    };
    request.is_for(scheme, host, is_pub_domain, reg_suffix)
}
