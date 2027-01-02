/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the Navigation API, with which pages of one address each can take part
//! in what links, forms and the back button do.
//! <https://html.spec.whatwg.org/multipage/#navigation-api>

pub(crate) mod navigateevent;
#[expect(clippy::module_inception)]
pub(crate) mod navigation;
pub(crate) mod navigationactivation;
pub(crate) mod navigationcurrententrychangeevent;
pub(crate) mod navigationdestination;
pub(crate) mod navigationhistoryentry;
pub(crate) mod navigationprecommitcontroller;
pub(crate) mod navigationtransition;

pub(crate) use self::navigation::Navigation;
