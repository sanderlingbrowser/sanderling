/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::time::{Duration, Instant};

use dom_struct::dom_struct;
use embedder_traits::{EmbedderMsg, ScreenMetrics};
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_base::generic_channel;

use crate::dom::bindings::codegen::Bindings::ScreenBinding::ScreenMethods;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::screenorientation::ScreenOrientation;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct Screen {
    reflector_: Reflector,
    window: Dom<Window>,
    orientation: MutNullableDom<ScreenOrientation>,
    /// Sanderling: the last answer of the embedder, and when it came.
    #[no_trace]
    #[ignore_malloc_size_of = "Holds nothing on the heap"]
    metrics: Cell<Option<(ScreenMetrics, Instant)>>,
}

/// Sanderling: scripts read these properties one after the other, and each question goes to another
/// process and back.
const METRICS_ARE_NEW: Duration = Duration::from_secs(1);

impl Screen {
    fn new_inherited(window: &Window) -> Screen {
        Screen {
            reflector_: Reflector::new(),
            window: Dom::from_ref(window),
            orientation: Default::default(),
            metrics: Default::default(),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<Screen> {
        reflect_dom_object(cx, Box::new(Screen::new_inherited(window)), window)
    }

    /// Retrives [`ScreenMetrics`] from the embedder.
    fn screen_metrics(&self) -> ScreenMetrics {
        if let Some((metrics, since)) = self.metrics.get() &&
            since.elapsed() < METRICS_ARE_NEW
        {
            return metrics;
        }
        let (sender, receiver) = generic_channel::channel().expect("Failed to create IPC channel!");

        self.window.send_to_embedder(EmbedderMsg::GetScreenMetrics(
            self.window.webview_id(),
            sender,
        ));

        let metrics = receiver.recv().unwrap_or_default();
        self.metrics.set(Some((metrics, Instant::now())));
        metrics
    }

    /// Sanderling: the window may be on another screen now.
    pub(crate) fn forget_metrics(&self) {
        self.metrics.set(None);
    }
}

impl ScreenMethods<crate::DomTypeHolder> for Screen {
    /// <https://drafts.csswg.org/cssom-view/#dom-screen-availwidth>
    fn AvailWidth(&self) -> Finite<f64> {
        Finite::wrap(self.screen_metrics().available_size.width as f64)
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-screen-availheight>
    fn AvailHeight(&self) -> Finite<f64> {
        Finite::wrap(self.screen_metrics().available_size.height as f64)
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-screen-width>
    fn Width(&self) -> Finite<f64> {
        Finite::wrap(self.screen_metrics().screen_size.width as f64)
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-screen-height>
    fn Height(&self) -> Finite<f64> {
        Finite::wrap(self.screen_metrics().screen_size.height as f64)
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-screen-colordepth>
    fn ColorDepth(&self) -> u32 {
        24
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-screen-pixeldepth>
    fn PixelDepth(&self) -> u32 {
        24
    }

    /// <https://w3c.github.io/screen-orientation/#dom-screen-orientation>
    fn Orientation(&self, cx: &mut JSContext) -> DomRoot<ScreenOrientation> {
        self.orientation
            .or_init(|| ScreenOrientation::new(cx, &self.window, self))
    }
}
