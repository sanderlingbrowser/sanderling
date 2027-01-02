/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the options of the methods that parse HTML, and what Trusted Types say to them.

use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsval::NullValue;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SanitizerBinding::{
    ParseHTMLUnsafeOptions, SanitizerConfig, SetHTMLOptions, SetHTMLUnsafeOptions,
};
use crate::dom::bindings::codegen::UnionTypes::{
    ParseHTMLUnsafeOptionsOrTrustedHTMLParserOptions, SanitizerOrSanitizerConfigOrSanitizerPresets,
    SetHTMLUnsafeOptionsOrTrustedHTMLParserOptions, TrustedHTMLOrString,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::csp::CspReporting;
use crate::dom::globalscope::GlobalScope;
use crate::dom::security::sanitizer::Sanitizer;
use crate::dom::trustedtypes::trustedhtml::TrustedHTML;
use crate::dom::trustedtypes::trustedtypepolicyfactory::{
    DEFAULT_SCRIPT_SINK_GROUP, TrustedTypePolicyFactory,
};
use crate::dom::window::Window;

/// <https://w3c.github.io/trusted-types/dist/spec/#trustedhtmlparseroptions>
#[dom_struct]
pub struct TrustedHTMLParserOptions {
    reflector_: Reflector,
    /// Only this object has it, so pages cannot change it.
    sanitizer: Option<Dom<Sanitizer>>,
    run_scripts: bool,
}

impl TrustedHTMLParserOptions {
    fn new_inherited(sanitizer: Option<&Sanitizer>, run_scripts: bool) -> Self {
        Self {
            reflector_: Reflector::new(),
            sanitizer: sanitizer.map(Dom::from_ref),
            run_scripts,
        }
    }

    /// `options` are from `TrustedTypePolicy::parser_options`, which made them immutable.
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        options: ParserOptions,
    ) -> DomRoot<Self> {
        let sanitizer = match &options.sanitizer {
            Some(SanitizerOrSanitizerConfigOrSanitizerPresets::Sanitizer(sanitizer)) => {
                Some(&**sanitizer)
            },
            _ => None,
        };
        reflect_dom_object(
            cx,
            Box::new(Self::new_inherited(sanitizer, options.run_scripts)),
            window,
        )
    }
}

/// `SetHTMLUnsafeOptions` and its relatives as one type.
#[derive(Clone, Default)]
pub(crate) struct ParserOptions {
    pub(crate) sanitizer: Option<SanitizerOrSanitizerConfigOrSanitizerPresets>,
    pub(crate) run_scripts: bool,
}

impl From<&SetHTMLOptions> for ParserOptions {
    fn from(options: &SetHTMLOptions) -> Self {
        Self {
            sanitizer: Some(options.sanitizer.clone()),
            run_scripts: false,
        }
    }
}

impl From<SetHTMLUnsafeOptions> for ParserOptions {
    fn from(options: SetHTMLUnsafeOptions) -> Self {
        Self {
            sanitizer: options.sanitizer,
            run_scripts: options.runScripts,
        }
    }
}

impl From<ParseHTMLUnsafeOptions> for ParserOptions {
    fn from(options: ParseHTMLUnsafeOptions) -> Self {
        Self {
            sanitizer: options.sanitizer,
            run_scripts: false,
        }
    }
}

impl From<&TrustedHTMLParserOptions> for ParserOptions {
    fn from(options: &TrustedHTMLParserOptions) -> Self {
        Self {
            sanitizer: options.sanitizer.as_ref().map(|sanitizer| {
                SanitizerOrSanitizerConfigOrSanitizerPresets::Sanitizer(sanitizer.as_rooted())
            }),
            run_scripts: options.run_scripts,
        }
    }
}

/// Options as a page gave them.
pub(crate) enum UnvettedParserOptions {
    /// A policy made them, so they need no look at the default policy.
    Trusted(ParserOptions),
    Untrusted(ParserOptions),
}

impl From<SetHTMLUnsafeOptionsOrTrustedHTMLParserOptions> for UnvettedParserOptions {
    fn from(options: SetHTMLUnsafeOptionsOrTrustedHTMLParserOptions) -> Self {
        match options {
            SetHTMLUnsafeOptionsOrTrustedHTMLParserOptions::SetHTMLUnsafeOptions(options) => {
                Self::Untrusted(options.into())
            },
            SetHTMLUnsafeOptionsOrTrustedHTMLParserOptions::TrustedHTMLParserOptions(options) => {
                Self::Trusted((&*options).into())
            },
        }
    }
}

impl From<ParseHTMLUnsafeOptionsOrTrustedHTMLParserOptions> for UnvettedParserOptions {
    fn from(options: ParseHTMLUnsafeOptionsOrTrustedHTMLParserOptions) -> Self {
        match options {
            ParseHTMLUnsafeOptionsOrTrustedHTMLParserOptions::ParseHTMLUnsafeOptions(options) => {
                Self::Untrusted(options.into())
            },
            ParseHTMLUnsafeOptionsOrTrustedHTMLParserOptions::TrustedHTMLParserOptions(
                options,
            ) => Self::Trusted((&*options).into()),
        }
    }
}

impl ParserOptions {
    /// Whether they neither remove anything nor run scripts.
    fn are_harmless(&self) -> bool {
        !self.run_scripts &&
            match &self.sanitizer {
                None => true,
                Some(SanitizerOrSanitizerConfigOrSanitizerPresets::SanitizerConfig(config)) => {
                    is_empty(config)
                },
                Some(_) => false,
            }
    }

    /// The sanitizer for the methods that are not safe, as an object that no page has.
    pub(crate) fn own_sanitizer(
        &self,
        cx: &mut JSContext,
        window: &Window,
    ) -> Fallible<Option<DomRoot<Sanitizer>>> {
        let Some(sanitizer) = &self.sanitizer else {
            return Ok(None);
        };
        let is_object = matches!(
            sanitizer,
            SanitizerOrSanitizerConfigOrSanitizerPresets::Sanitizer(_)
        );
        let sanitizer = Sanitizer::get_sanitizer_instance_from_options(cx, window, sanitizer, false)?;
        Ok(Some(if is_object {
            sanitizer.copy(cx, window)
        } else {
            sanitizer
        }))
    }

    /// <https://w3c.github.io/trusted-types/dist/spec/#get-trusted-type-compliant-parser-options-algorithm>
    ///
    /// Also returns whether a policy approved them. Then it has approved any markup with them.
    fn vet(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        sink: &str,
        needs_no_policy: bool,
    ) -> Fallible<(Self, bool)> {
        let default_policy = TrustedTypePolicyFactory::default_policy_of(cx, global);
        if let Some(policy) = default_policy.filter(|policy| policy.has_create_parser_options()) {
            rooted!(&in(cx) let mut type_name = NullValue());
            "TrustedHTMLParserOptions".to_jsval(cx, type_name.handle_mut());
            rooted!(&in(cx) let mut sink_value = NullValue());
            sink.to_jsval(cx, sink_value.handle_mut());
            let arguments = vec![type_name.handle(), sink_value.handle()];
            let options = policy.parser_options(cx, global.as_window(), &self, arguments)?;
            if let Some(options) = options {
                return Ok((options, true));
            }
        } else if needs_no_policy {
            return Ok((self, false));
        }

        let is_blocked = global.call_on_csp_list(|csp_list| {
            csp_list.should_sink_type_mismatch_violation_be_blocked_by_csp(
                cx,
                global,
                sink,
                DEFAULT_SCRIPT_SINK_GROUP,
                "",
            )
        });
        if is_blocked {
            return Err(Error::Type(
                c"Cannot use these options, expected TrustedHTMLParserOptions".to_owned(),
            ));
        }
        Ok((self, false))
    }
}

impl UnvettedParserOptions {
    /// What a method that streams needs: there is no markup yet that could be checked. Returns
    /// the options and whether a policy approved them.
    pub(crate) fn vet(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        sink: &str,
    ) -> Fallible<(ParserOptions, bool)> {
        self.vet_options(cx, global, sink, false)
    }

    /// With markup, options that do nothing are left to what checks that.
    fn vet_options(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        sink: &str,
        has_html: bool,
    ) -> Fallible<(ParserOptions, bool)> {
        match self {
            Self::Trusted(options) => Ok((options, true)),
            Self::Untrusted(options) if !needs_trusted_types(global) => Ok((options, true)),
            Self::Untrusted(options) => {
                let needs_no_policy = has_html && options.are_harmless();
                options.vet(cx, global, sink, needs_no_policy)
            },
        }
    }

    /// Returns the markup and the options to parse it with, as Trusted Types want them.
    pub(crate) fn vet_with_html(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        html: TrustedHTMLOrString,
        sink: &str,
    ) -> Fallible<(DOMString, ParserOptions)> {
        let (options, approved) = self.vet_options(cx, global, sink, true)?;
        let html = if approved {
            string_of(html)
        } else {
            TrustedHTML::get_trusted_type_compliant_string(cx, global, html, sink)?
        };
        Ok((html, options))
    }
}

fn needs_trusted_types(global: &GlobalScope) -> bool {
    global.call_on_csp_list(|csp_list| {
        csp_list.does_sink_type_require_trusted_types(DEFAULT_SCRIPT_SINK_GROUP, true)
    })
}

fn string_of(html: TrustedHTMLOrString) -> DOMString {
    match html {
        TrustedHTMLOrString::String(html) => html,
        TrustedHTMLOrString::TrustedHTML(html) => html.data().clone().root(),
    }
}

/// For `innerHTML` and the other ways without options of their own: like
/// [`TrustedHTML::get_trusted_type_compliant_string`], but the default policy can also ask for
/// options. They are only returned if they change anything.
pub(crate) fn html_with_options_from_policy(
    cx: &mut JSContext,
    global: &GlobalScope,
    html: TrustedHTMLOrString,
    sink: &str,
    is_html_document: impl FnOnce() -> bool,
    runs_scripts: bool,
) -> Fallible<(DOMString, Option<Box<ParserOptions>>)> {
    if !needs_trusted_types(global) {
        return Ok((string_of(html), None));
    }
    if !is_html_document() {
        let html = TrustedHTML::get_trusted_type_compliant_string(cx, global, html, sink)?;
        return Ok((html, None));
    }
    let options = ParserOptions {
        sanitizer: None,
        run_scripts: runs_scripts,
    };
    let (options, approved) = options.vet(cx, global, sink, true)?;
    let html = if approved {
        string_of(html)
    } else {
        TrustedHTML::get_trusted_type_compliant_string(cx, global, html, sink)?
    };
    let changes_nothing = options.sanitizer.is_none() && options.run_scripts == runs_scripts;
    Ok((html, (!changes_nothing).then(|| Box::new(options))))
}

fn is_empty(config: &SanitizerConfig) -> bool {
    let SanitizerConfig {
        attributes,
        comments,
        dataAttributes,
        elements,
        javascriptURLs,
        processingInstructions,
        removeAttributes,
        removeElements,
        removeProcessingInstructions,
        replaceWithChildrenElements,
    } = config;
    attributes.is_none() &&
        comments.is_none() &&
        dataAttributes.is_none() &&
        elements.is_none() &&
        javascriptURLs.is_none() &&
        processingInstructions.is_none() &&
        removeAttributes.is_none() &&
        removeElements.is_none() &&
        removeProcessingInstructions.is_none() &&
        replaceWithChildrenElements.is_none()
}
