//! What the engine is told to do, the same for windows, agents and the web platform tests.

use servo::Preferences;

/// Whether pages can use WebGPU: if the user has written it into the settings, or for one start
/// with `SANDERLING_WEBGPU=1`.
pub fn has_webgpu(setting: bool) -> bool {
    let is_chosen = || std::env::var_os("SANDERLING_WEBGPU").is_some_and(|value| value == "1");
    cfg!(feature = "webgpu") && (setting || is_chosen())
}

/// What the engine can do, for every kind of window.
pub fn preferences(has_webgl: bool) -> Preferences {
    // Parts of the style engine that Servo has no preferences for.
    stylo_static_prefs::set_pref!("layout.css.svg-properties.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.zoom.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.starting-style-at-rules.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.display-animations.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.view-transitions.enabled", true);
    stylo_static_prefs::set_pref!("dom.viewTransitions.cross-document.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.scroll-driven-animations.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.writing-mode.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.writing-mode.sideways.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.writing-mode.text-orientation.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.basic-shape-shape.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.nth-child-of.enabled", true);
    // Squircles and other corners.
    stylo_static_prefs::set_pref!("layout.css.corner-shape.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.ellipse-corners.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.filter-urls.enabled", true);
    // `light-dark()` for pictures, not only for colors.
    stylo_static_prefs::set_pref!("layout.css.light-dark.images.enabled", true);
    // `content: "x" / "what it means"`. Without it, newer icon fonts show no icons.
    stylo_static_prefs::set_pref!("layout.css.content.alt-text.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.tree-counting-functions.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.has-selector.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.at-scope.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.masking.enabled", true);
    // Menus and tooltips that a page places next to a button.
    stylo_static_prefs::set_pref!("layout.css.anchor-positioning.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.counters.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.style-queries.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.grid-template-subgrid-value.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.transform-box.enabled", true);
    // Smooth scrolling. What pages say about scrolling on at the end of a box is only read so far.
    stylo_static_prefs::set_pref!("layout.css.scroll-behavior.enabled", true);
    // `scrollbar-width` and `scrollbar-color`.
    stylo_static_prefs::set_pref!("layout.css.scrollbar-styling.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.overscroll-behavior.enabled", true);
    // Pages hide the parts of sliders with it.
    stylo_static_prefs::set_pref!("layout.css.appearance.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.text-overflow.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.line-clamp.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.display-webkit-box.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.text-wrap-style.balance.enabled", true);
    // Small text and marks above Japanese and Chinese characters.
    stylo_static_prefs::set_pref!("layout.css.display-ruby.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.ruby.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.text-emphasis.enabled", true);
    // Of these, only bold letters and small capitals are ever synthesized.
    stylo_static_prefs::set_pref!("layout.css.font-synthesis.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.font-size-adjust.enabled", true);
    // Formulas.
    stylo_static_prefs::set_pref!("layout.css.math-properties.enabled", true);
    // `ontouchstart` is how many pages find out whether there is a touch screen.
    let has_touch_screen = servo::TOUCH_POINTS.load(std::sync::atomic::Ordering::Relaxed) > 0;
    Preferences {
        dom_touch_events_legacy_apis_enabled: has_touch_screen,
        // `MathMLElement`.
        mathml_core_enabled: true,
        // Servo has this switched off. The engine folder has what it lacks.
        dom_indexeddb_enabled: true,
        // Many sites and extensions use these. Servo has them, but still switched off.
        dom_adoptedstylesheet_enabled: true,
        dom_async_clipboard_enabled: true,
        dom_composition_event_enabled: true,
        // For text boxes with formatted text, which most chats have.
        // For uploading folders.
        dom_entries_api_enabled: true,
        dom_exec_command_enabled: true,
        dom_fontface_enabled: true,
        // The browser asks the user, and the system where they are.
        dom_geolocation_enabled: true,
        dom_wakelock_enabled: true,
        dom_intersection_observer_enabled: true,
        dom_notification_enabled: true,
        dom_permissions_enabled: true,
        dom_serviceworker_enabled: true,
        dom_storage_manager_api_enabled: true,
        dom_webrtc_enabled: true,
        dom_offscreen_canvas_enabled: true,
        dom_visual_viewport_enabled: true,
        // `Element.animate()`.
        dom_web_animations_enabled: true,
        dom_webgl2_enabled: has_webgl,
        // Its name is from Servo's tests. A page that asks for WebGL gets null.
        webgl_testing_context_creation_error: !has_webgl,
        layout_css_aspect_ratio_enabled: true,
        layout_css_columns_enabled: true,
        layout_css_writing_mode_enabled: true,
        // Include the script thread in Stylo's pool. Keep Servo's three participants
        // on smaller machines and leave room for painting and script compilation.
        layout_threads: std::thread::available_parallelism()
            .map_or(3, |cpus| (cpus.get() / 2).clamp(3, 6) as u64),
        layout_css_container_queries_enabled: true,
        layout_css_backdrop_filter_enabled: true,
        // Without this, bold text in a variable font is as thin as the rest.
        layout_css_font_variations_enabled: true,
        layout_css_webkit_text_fill_color_enabled: true,
        user_agent: crate::identity::user_agent(),
        // The page before stays in memory for the back button, for `KEEP_LEFT_PAGES_FOR`. Others
        // are loaded again, mostly from the cache.
        session_history_max_length: 1,
        ..Preferences::default()
    }
}
