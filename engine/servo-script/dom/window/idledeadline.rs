/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::time::{Duration, Instant};

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::IdleDeadlineBinding::IdleDeadlineMethods;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::DomRoot;
use crate::dom::window::Window;

/// How long a callback may take, if nothing else is known to come.
/// <https://w3c.github.io/requestidlecallback/#why50>
const LONGEST: Duration = Duration::from_millis(50);

/// <https://w3c.github.io/requestidlecallback/#the-idledeadline-interface>
#[dom_struct]
pub(crate) struct IdleDeadline {
    reflector_: Reflector,
    ends_at: Instant,
    did_timeout: bool,
}

impl IdleDeadline {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        did_timeout: bool,
    ) -> DomRoot<IdleDeadline> {
        let now = Instant::now();
        let deadline = IdleDeadline {
            reflector_: Reflector::new(),
            ends_at: if did_timeout { now } else { now + LONGEST },
            did_timeout,
        };
        reflect_dom_object(cx, Box::new(deadline), window)
    }
}

impl IdleDeadlineMethods<crate::DomTypeHolder> for IdleDeadline {
    /// <https://w3c.github.io/requestidlecallback/#dom-idledeadline-timeremaining>
    fn TimeRemaining(&self) -> Finite<f64> {
        let left = self.ends_at.saturating_duration_since(Instant::now());
        Finite::wrap(left.as_secs_f64() * 1000.0)
    }

    /// <https://w3c.github.io/requestidlecallback/#dom-idledeadline-didtimeout>
    fn DidTimeout(&self) -> bool {
        self.did_timeout
    }
}
