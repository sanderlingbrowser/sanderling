/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#[cfg(feature = "devtools")]
mod devtools;
mod debugger;
pub(crate) mod document_collection;
pub(crate) mod document_loader;
pub(crate) mod known_cookies;
pub(crate) mod known_storage;
mod page_transitions;
mod prepared_work;
mod script_mutation_observers;
#[expect(unsafe_code)]
pub(crate) mod script_thread;
pub(crate) mod script_window_proxies;
pub(crate) mod recording;
pub(crate) mod slow_steps;
mod svg_font;
pub(crate) mod timers;
pub(crate) mod webdriver_handlers;
