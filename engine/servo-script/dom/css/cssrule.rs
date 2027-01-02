/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::Reflector;
use style::shared_lock::{SharedRwLock, SharedRwLockReadGuard};
use style::stylesheets::{CssRule as StyleCssRule, CssRuleType};

use super::csscontainerrule::CSSContainerRule;
use super::csscounterstylerule::CSSCounterStyleRule;
use super::cssfontfacerule::CSSFontFaceRule;
use super::cssfontfeaturevaluesrule::CSSFontFeatureValuesRule;
use super::cssimportrule::CSSImportRule;
use super::csskeyframerule::CSSKeyframeRule;
use super::csskeyframesrule::CSSKeyframesRule;
use super::cssfunctiondeclarations::CSSFunctionDeclarations;
use super::cssfunctionrule::CSSFunctionRule;
use super::csslayerblockrule::CSSLayerBlockRule;
use super::cssstartingstylerule::CSSStartingStyleRule;
use super::csslayerstatementrule::CSSLayerStatementRule;
use super::cssviewtransitionrule::CSSViewTransitionRule;
use super::cssmediarule::CSSMediaRule;
use super::cssnamespacerule::CSSNamespaceRule;
use super::cssnesteddeclarations::CSSNestedDeclarations;
use super::csspositiontryrule::CSSPositionTryRule;
use super::csspropertyrule::CSSPropertyRule;
use super::cssscoperule::CSSScopeRule;
use super::cssstylerule::CSSStyleRule;
use super::cssstylesheet::CSSStyleSheet;
use super::csssupportsrule::CSSSupportsRule;
use super::cssunsupportedrule::CSSUnsupportedRule;
use crate::dom::bindings::codegen::Bindings::CSSRuleBinding::CSSRuleMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::cssgroupingrule::CSSGroupingRule;
use crate::dom::window::Window;

/// Added for Sanderling: whether what is directly in `rule` is part of a `@function` rule.
fn is_in_function(rule: Option<&CSSGroupingRule>) -> bool {
    let mut next = rule.map(DomRoot::from_ref);
    while let Some(rule) = next {
        if rule.is::<CSSFunctionRule>() {
            return true;
        }
        next = rule.upcast::<CSSRule>().parent_rule().map(DomRoot::from_ref);
    }
    false
}

#[dom_struct]
pub(crate) struct CSSRule {
    reflector_: Reflector,
    parent_rule: Option<Dom<CSSGroupingRule>>,
    parent_stylesheet: Dom<CSSStyleSheet>,

    /// Whether the parentStyleSheet attribute should return null.
    /// We keep parent_stylesheet in that case because insertRule needs it
    /// for the stylesheet’s base URL and namespace prefixes.
    parent_stylesheet_removed: Cell<bool>,

    /// Added for Sanderling: the `@keyframes` rule that this is in, which is not a grouping rule.
    parent_keyframes_rule: MutNullableDom<CSSRule>,

    /// Added for Sanderling: the rule has been taken out of its parent rule.
    is_removed_from_parent: Cell<bool>,
}

impl CSSRule {
    pub(crate) fn new_inherited(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
    ) -> CSSRule {
        CSSRule {
            reflector_: Reflector::new(),
            parent_rule: parent_rule.map(Dom::from_ref),
            parent_stylesheet: Dom::from_ref(parent_stylesheet),
            parent_stylesheet_removed: Cell::new(false),
            parent_keyframes_rule: Default::default(),
            is_removed_from_parent: Cell::new(false),
        }
    }

    pub(crate) fn as_specific(&self) -> &dyn SpecificCSSRule {
        if let Some(rule) = self.downcast::<CSSStyleRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSFontFaceRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSKeyframesRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSMediaRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSNamespaceRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSKeyframeRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSImportRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSContainerRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSSupportsRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSStartingStyleRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSLayerBlockRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSScopeRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSViewTransitionRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSLayerStatementRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSFunctionRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSFunctionDeclarations>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSNestedDeclarations>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSPositionTryRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSPropertyRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSFontFeatureValuesRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSCounterStyleRule>() {
            rule as &dyn SpecificCSSRule
        } else if let Some(rule) = self.downcast::<CSSUnsupportedRule>() {
            rule as &dyn SpecificCSSRule
        } else {
            unreachable!()
        }
    }

    // Given a StyleCssRule, create a new instance of a derived class of
    // CSSRule based on which rule it is
    pub(crate) fn new_specific(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        rule: StyleCssRule,
    ) -> DomRoot<CSSRule> {
        // be sure to update the match in as_specific when this is updated
        match rule {
            StyleCssRule::Import(s) => DomRoot::upcast(CSSImportRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::Style(s) => DomRoot::upcast(CSSStyleRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::FontFace(s) => DomRoot::upcast(CSSFontFaceRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::FontFeatureValues(rule) => DomRoot::upcast(
                CSSFontFeatureValuesRule::new(cx, window, parent_rule, parent_stylesheet, rule),
            ),
            StyleCssRule::CounterStyle(rule) => DomRoot::upcast(CSSCounterStyleRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                rule,
            )),
            StyleCssRule::Keyframes(s) => DomRoot::upcast(CSSKeyframesRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::Media(s) => DomRoot::upcast(CSSMediaRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::Namespace(s) => DomRoot::upcast(CSSNamespaceRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::Supports(s) => DomRoot::upcast(CSSSupportsRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            rule @ StyleCssRule::Page(_) => DomRoot::upcast(CSSUnsupportedRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                rule,
            )),
            StyleCssRule::Container(s) => DomRoot::upcast(CSSContainerRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            rule @ StyleCssRule::Document(_) => DomRoot::upcast(CSSUnsupportedRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                rule,
            )),
            StyleCssRule::LayerBlock(s) => DomRoot::upcast(CSSLayerBlockRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::LayerStatement(s) => DomRoot::upcast(CSSLayerStatementRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            rule @ StyleCssRule::FontPaletteValues(_) => DomRoot::upcast(CSSUnsupportedRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                rule,
            )),
            StyleCssRule::Property(s) => DomRoot::upcast(CSSPropertyRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            rule @ StyleCssRule::Margin(_) => DomRoot::upcast(CSSUnsupportedRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                rule,
            )),
            StyleCssRule::Scope(s) => DomRoot::upcast(CSSScopeRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::PositionTry(s) => DomRoot::upcast(CSSPositionTryRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::StartingStyle(s) => DomRoot::upcast(CSSStartingStyleRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            rule @ StyleCssRule::CustomMedia(_) => {
                DomRoot::upcast(CSSUnsupportedRule::new(
                    cx,
                    window,
                    parent_rule,
                    parent_stylesheet,
                    rule,
                ))
            },
            StyleCssRule::Function(s) => DomRoot::upcast(CSSFunctionRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::NestedDeclarations(s) if is_in_function(parent_rule) => {
                DomRoot::upcast(CSSFunctionDeclarations::new(
                    cx,
                    window,
                    parent_rule,
                    parent_stylesheet,
                    s,
                ))
            },
            StyleCssRule::NestedDeclarations(s) => DomRoot::upcast(CSSNestedDeclarations::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                s,
            )),
            StyleCssRule::ViewTransition(rule) => DomRoot::upcast(CSSViewTransitionRule::new(
                cx,
                window,
                parent_rule,
                parent_stylesheet,
                rule,
            )),
            rule @ StyleCssRule::AppearanceBase(_) => {
                DomRoot::upcast(CSSUnsupportedRule::new(
                    cx,
                    window,
                    parent_rule,
                    parent_stylesheet,
                    rule,
                ))
            },
        }
    }

    /// Sets owner sheet/rule to null
    pub(crate) fn detach(&self) {
        self.deparent();
        self.is_removed_from_parent.set(true);
    }

    pub(super) fn set_parent_keyframes_rule(&self, rule: Option<&CSSRule>) {
        self.parent_keyframes_rule.set(rule);
    }

    /// Sets owner sheet to null (and does the same for all children)
    pub(crate) fn deparent(&self) {
        self.parent_stylesheet_removed.set(true);
        // https://github.com/w3c/csswg-drafts/issues/722
        // Spec doesn't ask us to do this, but it makes sense
        // and browsers implement this behavior
        self.as_specific().deparent_children();
        if let Some(rule) = self.downcast::<CSSGroupingRule>() {
            rule.deparent_children();
        }
    }

    pub(crate) fn parent_rule(&self) -> Option<&CSSGroupingRule> {
        self.parent_rule.as_deref()
    }

    pub(crate) fn parent_stylesheet(&self) -> &CSSStyleSheet {
        &self.parent_stylesheet
    }

    pub(crate) fn shared_lock(&self) -> &SharedRwLock {
        self.parent_stylesheet.shared_lock()
    }

    pub(crate) fn rule_type(&self) -> CssRuleType {
        self.as_specific().ty()
    }

    pub(crate) fn update_rule(&self, style_rule: &StyleCssRule, guard: &SharedRwLockReadGuard) {
        match style_rule {
            StyleCssRule::Import(s) => {
                if let Some(rule) = self.downcast::<CSSImportRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::Style(s) => {
                if let Some(rule) = self.downcast::<CSSStyleRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::FontFace(s) => {
                if let Some(rule) = self.downcast::<CSSFontFaceRule>() {
                    rule.update_rule(s.clone());
                }
            },
            StyleCssRule::FontFeatureValues(_) => {
                // Sanderling: a CSSFontFeatureValuesRule has no live update path yet. Leaving the
                // already-parsed rule in place is safe.
            },
            StyleCssRule::CounterStyle(s) => {
                if let Some(rule) = self.downcast::<CSSCounterStyleRule>() {
                    rule.update_rule(s.clone());
                }
            },
            StyleCssRule::Keyframes(s) => {
                if let Some(rule) = self.downcast::<CSSKeyframesRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::Media(s) => {
                if let Some(rule) = self.downcast::<CSSMediaRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::Namespace(s) => {
                if let Some(rule) = self.downcast::<CSSNamespaceRule>() {
                    rule.update_rule(s.clone());
                }
            },
            StyleCssRule::Supports(s) => {
                if let Some(rule) = self.downcast::<CSSSupportsRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::Page(_) => {
                if let Some(rule) = self.downcast::<CSSUnsupportedRule>() {
                    rule.update_rule(style_rule.clone());
                }
            },
            StyleCssRule::Container(s) => {
                if let Some(rule) = self.downcast::<CSSContainerRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::Document(_) => {
                if let Some(rule) = self.downcast::<CSSUnsupportedRule>() {
                    rule.update_rule(style_rule.clone());
                }
            },
            StyleCssRule::LayerBlock(s) => {
                if let Some(rule) = self.downcast::<CSSLayerBlockRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::LayerStatement(s) => {
                if let Some(rule) = self.downcast::<CSSLayerStatementRule>() {
                    rule.update_rule(s.clone());
                }
            },
            StyleCssRule::FontPaletteValues(_) => {
                if let Some(rule) = self.downcast::<CSSUnsupportedRule>() {
                    rule.update_rule(style_rule.clone());
                }
            },
            StyleCssRule::Property(s) => {
                if let Some(rule) = self.downcast::<CSSPropertyRule>() {
                    rule.update_rule(s.clone());
                }
            },
            StyleCssRule::Margin(_) => {
                if let Some(rule) = self.downcast::<CSSUnsupportedRule>() {
                    rule.update_rule(style_rule.clone());
                }
            },
            StyleCssRule::Scope(s) => {
                if let Some(rule) = self.downcast::<CSSScopeRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::PositionTry(s) => {
                if let Some(rule) = self.downcast::<CSSPositionTryRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::StartingStyle(s) => {
                if let Some(rule) = self.downcast::<CSSStartingStyleRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::CustomMedia(_) => {
                if let Some(rule) = self.downcast::<CSSUnsupportedRule>() {
                    rule.update_rule(style_rule.clone());
                }
            },
            StyleCssRule::Function(s) => {
                if let Some(rule) = self.downcast::<CSSFunctionRule>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::NestedDeclarations(s) => {
                if let Some(rule) = self.downcast::<CSSFunctionDeclarations>() {
                    rule.update_rule(s.clone(), guard);
                }
                if let Some(rule) = self.downcast::<CSSNestedDeclarations>() {
                    rule.update_rule(s.clone(), guard);
                }
            },
            StyleCssRule::ViewTransition(s) => {
                if let Some(rule) = self.downcast::<CSSViewTransitionRule>() {
                    rule.update_rule(s.clone());
                }
            },
            StyleCssRule::AppearanceBase(_) => {
                if let Some(rule) = self.downcast::<CSSUnsupportedRule>() {
                    rule.update_rule(style_rule.clone());
                }
            },
        }
    }
}

impl CSSRuleMethods<crate::DomTypeHolder> for CSSRule {
    /// <https://drafts.csswg.org/cssom/#dom-cssrule-type>
    fn Type(&self) -> u16 {
        let rule_type = self.as_specific().ty() as u16;
        // Per https://drafts.csswg.org/cssom/#dom-cssrule-type for constants > 15
        // we return 0.
        if rule_type > 15 { 0 } else { rule_type }
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssrule-parentrule>
    fn GetParentRule(&self) -> Option<DomRoot<CSSRule>> {
        if self.is_removed_from_parent.get() {
            return None;
        }
        self.parent_rule
            .as_ref()
            .map(|rule| DomRoot::from_ref(rule.upcast::<CSSRule>()))
            .or_else(|| self.parent_keyframes_rule.get())
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssrule-parentstylesheet>
    fn GetParentStyleSheet(&self) -> Option<DomRoot<CSSStyleSheet>> {
        if self.parent_stylesheet_removed.get() {
            None
        } else {
            Some(DomRoot::from_ref(&*self.parent_stylesheet))
        }
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssrule-csstext>
    fn CssText(&self) -> DOMString {
        self.as_specific().get_css()
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssrule-csstext>
    fn SetCssText(&self, _: DOMString) {
        // do nothing
    }
}

pub(crate) trait SpecificCSSRule {
    fn ty(&self) -> CssRuleType;
    fn get_css(&self) -> DOMString;
    /// Remove parentStylesheet from all transitive children
    fn deparent_children(&self) {
        // most CSSRules do nothing here
    }
}
