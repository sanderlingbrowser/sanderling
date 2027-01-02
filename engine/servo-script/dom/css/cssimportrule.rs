/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::media_queries::MediaList as StyleMediaList;
use style::shared_lock::{Locked, SharedRwLockReadGuard, ToCssWithGuard};
use style::stylesheets::import_rule::{ImportLayer, ImportSheet};
use style::stylesheets::{CssRuleType, ImportRule};
use style_traits::ToCss;

use super::cssrule::{CSSRule, SpecificCSSRule};
use super::cssstylesheet::CSSStyleSheet;
use crate::dom::bindings::codegen::Bindings::CSSImportRuleBinding::CSSImportRuleMethods;
use crate::dom::bindings::codegen::Bindings::CSSRuleBinding::CSSRuleMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::cssgroupingrule::CSSGroupingRule;
use crate::dom::medialist::MediaList;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct CSSImportRule {
    css_rule: CSSRule,
    #[ignore_malloc_size_of = "Stylo"]
    #[no_trace]
    import_rule: RefCell<Arc<Locked<ImportRule>>>,
    media_list: MutNullableDom<MediaList>,
    style_sheet: MutNullableDom<CSSStyleSheet>,
}

impl CSSImportRule {
    fn new_inherited(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        import_rule: Arc<Locked<ImportRule>>,
    ) -> Self {
        CSSImportRule {
            css_rule: CSSRule::new_inherited(parent_rule, parent_stylesheet),
            import_rule: RefCell::new(import_rule),
            media_list: Default::default(),
            style_sheet: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        import_rule: Arc<Locked<ImportRule>>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self::new_inherited(
                parent_rule,
                parent_stylesheet,
                import_rule,
            )),
            window,
        )
    }

    pub(crate) fn update_rule(
        &self,
        import_rule: Arc<Locked<ImportRule>>,
        guard: &SharedRwLockReadGuard,
    ) {
        if let Some(sheet) = self.style_sheet.get() &&
            let ImportSheet::Sheet(style_sheet) = &import_rule.read_with(guard).stylesheet
        {
            sheet.update_style_stylesheet(style_sheet, guard);
        }
        if let Some(media_list) = self.media_list.get() {
            media_list.update_media_list(self.style_media_list(&import_rule));
        }
        *self.import_rule.borrow_mut() = import_rule;
    }
}

impl CSSImportRule {
    fn style_media_list(
        &self,
        import_rule: &Arc<Locked<ImportRule>>,
    ) -> Arc<Locked<StyleMediaList>> {
        let shared_lock = self.css_rule.shared_lock();
        let guard = shared_lock.read();
        match &import_rule.read_with(&guard).stylesheet {
            ImportSheet::Sheet(sheet) => sheet.media.clone(),
            // The list is not known without a stylesheet.
            _ => Arc::new(shared_lock.wrap(StyleMediaList::empty())),
        }
    }
}

impl SpecificCSSRule for CSSImportRule {
    fn ty(&self) -> CssRuleType {
        CssRuleType::Import
    }

    fn get_css(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        self.import_rule
            .borrow()
            .read_with(&guard)
            .to_css_string(&guard)
            .into()
    }

    fn deparent_children(&self) {
        if let Some(style_sheet) = self.style_sheet.get() {
            style_sheet.clear_owner_rule();
        }
    }
}

impl CSSImportRuleMethods<crate::DomTypeHolder> for CSSImportRule {
    /// <https://drafts.csswg.org/cssom-1/#dom-cssimportrule-href>
    fn Href(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        let import_rule = self.import_rule.borrow();
        import_rule.read_with(&guard).url.original().into()
    }

    /// <https://drafts.csswg.org/cssom-1/#dom-cssimportrule-media>
    fn Media(&self, cx: &mut JSContext) -> DomRoot<MediaList> {
        if let Some(style_sheet) = self.GetStyleSheet(cx) {
            return style_sheet.medialist(cx);
        }
        self.media_list.or_init(|| {
            MediaList::new(
                cx,
                self.global().as_window(),
                self.css_rule.parent_stylesheet(),
                self.style_media_list(&self.import_rule.borrow()),
            )
        })
    }

    /// <https://drafts.csswg.org/cssom-1/#dom-cssimportrule-stylesheet>
    fn GetStyleSheet(&self, cx: &mut JSContext) -> Option<DomRoot<CSSStyleSheet>> {
        let (sheet, url, origin_clean) = {
            let guard = self.css_rule.shared_lock().read();
            let import_rule = self.import_rule.borrow();
            let import_rule = import_rule.read_with(&guard);
            // There is none until it is loaded.
            let ImportSheet::Sheet(sheet) = &import_rule.stylesheet else {
                return None;
            };
            let url = match import_rule.url.url() {
                Some(url) => url.as_str().into(),
                None => import_rule.url.original().into(),
            };
            (sheet.clone(), url, import_rule.origin_clean)
        };
        Some(
            self.style_sheet
                .or_init(|| CSSStyleSheet::new_imported(cx, self, url, sheet, origin_clean)),
        )
    }

    /// <https://drafts.csswg.org/cssom-1/#dom-cssimportrule-supportstext>
    fn GetSupportsText(&self) -> Option<DOMString> {
        let guard = self.css_rule.shared_lock().read();
        let import_rule = self.import_rule.borrow();
        let supports = import_rule.read_with(&guard).supports.as_ref()?;
        Some(supports.condition.to_css_string().into())
    }

    /// <https://drafts.csswg.org/cssom-1/#dom-cssimportrule-layername>
    fn GetLayerName(&self) -> Option<DOMString> {
        let guard = self.css_rule.shared_lock().read();
        match &self.import_rule.borrow().read_with(&guard).layer {
            ImportLayer::None => None,
            ImportLayer::Anonymous => Some(DOMString::new()),
            ImportLayer::Named(name) => Some(name.to_css_string().into()),
        }
    }
}
