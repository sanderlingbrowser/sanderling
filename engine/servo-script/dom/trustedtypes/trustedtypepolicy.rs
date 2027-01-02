/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ConversionResult;
use js::jsval::UndefinedValue;
use js::rust::HandleValue;
use script_bindings::callback::TracedCallback;
use script_bindings::reflector::{DomObject, Reflector, reflect_dom_object};
use strum::AsRefStr;

use crate::dom::bindings::callback::ExceptionHandling;
use crate::dom::bindings::codegen::Bindings::SanitizerBinding::SetHTMLUnsafeOptions;
use crate::dom::bindings::codegen::Bindings::TrustedTypePolicyBinding::TrustedTypePolicyMethods;
use crate::dom::bindings::codegen::Bindings::TrustedTypePolicyFactoryBinding::{
    CreateHTMLCallback, CreateParserOptionsCallback, CreateScriptCallback, CreateScriptURLCallback,
    TrustedTypePolicyOptions,
};
use crate::dom::bindings::codegen::UnionTypes::{
    SanitizerOrSanitizerConfigOrSanitizerPresets,
    TrustedHTMLOrTrustedScriptOrTrustedScriptURLOrString as TrustedTypeOrString,
};
use crate::dom::bindings::error::Error::{JSFailed, Type};
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use crate::dom::trustedtypes::trustedhtml::TrustedHTML;
use crate::dom::trustedtypes::trustedhtmlparseroptions::{ParserOptions, TrustedHTMLParserOptions};
use crate::dom::trustedtypes::trustedscript::TrustedScript;
use crate::dom::trustedtypes::trustedscripturl::TrustedScriptURL;
use crate::dom::window::Window;

#[dom_struct]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub struct TrustedTypePolicy {
    reflector_: Reflector,

    name: String,

    create_html: Option<TracedCallback<CreateHTMLCallback>>,
    create_script: Option<TracedCallback<CreateScriptCallback>>,
    create_script_url: Option<TracedCallback<CreateScriptURLCallback>>,
    create_parser_options: Option<TracedCallback<CreateParserOptionsCallback>>,
}

#[derive(AsRefStr, Clone)]
pub(crate) enum TrustedType {
    TrustedHTML,
    TrustedScript,
    TrustedScriptURL,
}

impl TrustedType {
    pub(crate) fn matches_idl_trusted_type(&self, idl_trusted_type: &TrustedTypeOrString) -> bool {
        match self {
            TrustedType::TrustedHTML => {
                matches!(idl_trusted_type, TrustedTypeOrString::TrustedHTML(_))
            },
            TrustedType::TrustedScript => {
                matches!(idl_trusted_type, TrustedTypeOrString::TrustedScript(_))
            },
            TrustedType::TrustedScriptURL => {
                matches!(idl_trusted_type, TrustedTypeOrString::TrustedScriptURL(_))
            },
        }
    }
}

impl TrustedTypePolicy {
    fn new_inherited(name: String, options: &TrustedTypePolicyOptions) -> Self {
        Self {
            reflector_: Reflector::new(),
            name,
            create_html: options.createHTML.clone(),
            create_script: options.createScript.clone(),
            create_script_url: options.createScriptURL.clone(),
            create_parser_options: options.createParserOptions.clone(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        name: String,
        options: &TrustedTypePolicyOptions,
        global: &GlobalScope,
    ) -> DomRoot<Self> {
        reflect_dom_object(cx, Box::new(Self::new_inherited(name, options)), global)
    }

    pub(crate) fn has_create_parser_options(&self) -> bool {
        self.create_parser_options.is_some()
    }

    /// Sanderling: what `createParserOptions` makes of the options, or nothing if that is null.
    ///
    /// The policy gets a copy of the sanitizer, and what comes back is copied too, so that later
    /// changes do nothing.
    pub(crate) fn parser_options(
        &self,
        cx: &mut JSContext,
        window: &Window,
        options: &ParserOptions,
        arguments: Vec<HandleValue>,
    ) -> Fallible<Option<ParserOptions>> {
        let Some(callback) = &self.create_parser_options else {
            return Err(Type(c"The policy has no createParserOptions".to_owned()));
        };
        let options = SetHTMLUnsafeOptions {
            sanitizer: options
                .own_sanitizer(cx, window)?
                .map(SanitizerOrSanitizerConfigOrSanitizerPresets::Sanitizer),
            runScripts: options.run_scripts,
        };
        rooted!(&in(cx) let mut value = UndefinedValue());
        callback.Call__(
            cx,
            &options,
            arguments,
            value.handle_mut(),
            ExceptionHandling::Rethrow,
        )?;
        if value.is_null_or_undefined() {
            return Ok(None);
        }
        let options = match SetHTMLUnsafeOptions::new(cx, value.handle()) {
            Ok(ConversionResult::Success(options)) => ParserOptions::from(options),
            Ok(ConversionResult::Failure(error)) => return Err(Type(error.into_owned())),
            Err(()) => return Err(JSFailed),
        };
        Ok(Some(ParserOptions {
            sanitizer: options
                .own_sanitizer(cx, window)?
                .map(SanitizerOrSanitizerConfigOrSanitizerPresets::Sanitizer),
            run_scripts: options.run_scripts,
        }))
    }

    /// <https://w3c.github.io/trusted-types/dist/spec/#get-trusted-type-policy-value-algorithm>
    fn check_callback_if_missing(throw_if_missing: bool) -> Fallible<Option<DOMString>> {
        // Step 3.1: If throwIfMissing throw a TypeError.
        if throw_if_missing {
            Err(Type(c"Cannot find type".to_owned()))
        } else {
            // Step 3.2: Else return null.
            Ok(None)
        }
    }

    /// <https://w3c.github.io/trusted-types/dist/spec/#get-trusted-type-policy-value-algorithm>
    pub(crate) fn get_trusted_type_policy_value(
        &self,
        cx: &mut js::context::JSContext,
        expected_type: TrustedType,
        input: DOMString,
        arguments: Vec<HandleValue>,
        throw_if_missing: bool,
    ) -> Fallible<Option<DOMString>> {
        // Step 1: Let functionName be a function name for the given trustedTypeName, based on the following table:
        match expected_type {
            TrustedType::TrustedHTML => match &self.create_html {
                // Step 3: If function is null, then:
                None => TrustedTypePolicy::check_callback_if_missing(throw_if_missing),
                // Step 2: Let function be policy’s options[functionName].
                Some(callback) => {
                    // Step 4: Let policyValue be the result of invoking function with value as a first argument,
                    // items of arguments as subsequent arguments, and callback **this** value set to undefined,
                    // rethrowing any exceptions.
                    callback.Call__(cx, input, arguments, ExceptionHandling::Rethrow)
                },
            },
            TrustedType::TrustedScript => match &self.create_script {
                // Step 3: If function is null, then:
                None => TrustedTypePolicy::check_callback_if_missing(throw_if_missing),
                // Step 2: Let function be policy’s options[functionName].
                Some(callback) => {
                    // Step 4: Let policyValue be the result of invoking function with value as a first argument,
                    // items of arguments as subsequent arguments, and callback **this** value set to undefined,
                    // rethrowing any exceptions.
                    callback.Call__(cx, input, arguments, ExceptionHandling::Rethrow)
                },
            },
            TrustedType::TrustedScriptURL => match &self.create_script_url {
                // Step 3: If function is null, then:
                None => TrustedTypePolicy::check_callback_if_missing(throw_if_missing),
                // Step 2: Let function be policy’s options[functionName].
                Some(callback) => {
                    // Step 4: Let policyValue be the result of invoking function with value as a first argument,
                    // items of arguments as subsequent arguments, and callback **this** value set to undefined,
                    // rethrowing any exceptions.
                    callback
                        .Call__(cx, input, arguments, ExceptionHandling::Rethrow)
                        .map(|result| result.map(DOMString::from))
                },
            },
        }
    }

    /// This does not take all arguments as specified. That's because the return type of the
    /// trusted type function and object are not the same. 2 of the 3 string callbacks return
    /// a DOMString, while the other one returns an USVString. Additionally, all three callbacks
    /// have a unique type signature in WebIDL.
    ///
    /// To circumvent these type problems, rather than implementing the full functionality here,
    /// part of the algorithm is implemented on the caller side. There, we only call the callback
    /// and create the object. The rest of the machinery is ensuring the right values pass through
    /// to the relevant callbacks.
    ///
    /// <https://w3c.github.io/trusted-types/dist/spec/#create-a-trusted-type-algorithm>
    fn create_trusted_type<R, TrustedTypeCallback>(
        &self,
        cx: &mut js::context::JSContext,
        expected_type: TrustedType,
        input: DOMString,
        arguments: Vec<HandleValue>,
        trusted_type_creation_callback: TrustedTypeCallback,
    ) -> Fallible<DomRoot<R>>
    where
        R: DomObject,
        TrustedTypeCallback: FnOnce(&mut js::context::JSContext, DOMString) -> DomRoot<R>,
    {
        // Step 1: Let policyValue be the result of executing Get Trusted Type policy value
        // with the same arguments as this algorithm and additionally true as throwIfMissing.
        let policy_value =
            self.get_trusted_type_policy_value(cx, expected_type, input, arguments, true);
        match policy_value {
            // Step 2: If the algorithm threw an error, rethrow the error and abort the following steps.
            Err(error) => Err(error),
            Ok(policy_value) => {
                // Step 3: Let dataString be the result of stringifying policyValue.
                let data_string = match policy_value {
                    Some(value) => value,
                    // Step 4: If policyValue is null or undefined, set dataString to the empty string.
                    None => DOMString::new(),
                };
                // Step 5: Return a new instance of an interface with a type name trustedTypeName,
                // with its associated data value set to dataString.
                Ok(trusted_type_creation_callback(cx, data_string))
            },
        }
    }
}

impl TrustedTypePolicyMethods<crate::DomTypeHolder> for TrustedTypePolicy {
    /// <https://www.w3.org/TR/trusted-types/#dom-trustedtypepolicy-name>
    fn Name(&self) -> DOMString {
        DOMString::from(&*self.name)
    }
    /// <https://www.w3.org/TR/trusted-types/#dom-trustedtypepolicy-createhtml>
    fn CreateHTML(
        &self,
        cx: &mut js::context::JSContext,
        input: DOMString,
        arguments: Vec<HandleValue>,
    ) -> Fallible<DomRoot<TrustedHTML>> {
        self.create_trusted_type(
            cx,
            TrustedType::TrustedHTML,
            input,
            arguments,
            |cx, data_string| TrustedHTML::new(cx, data_string, &self.global()),
        )
    }
    /// <https://www.w3.org/TR/trusted-types/#dom-trustedtypepolicy-createscript>
    fn CreateScript(
        &self,
        cx: &mut js::context::JSContext,
        input: DOMString,
        arguments: Vec<HandleValue>,
    ) -> Fallible<DomRoot<TrustedScript>> {
        self.create_trusted_type(
            cx,
            TrustedType::TrustedScript,
            input,
            arguments,
            |cx, data_string| TrustedScript::new(cx, data_string, &self.global()),
        )
    }
    /// <https://www.w3.org/TR/trusted-types/#dom-trustedtypepolicy-createscripturl>
    fn CreateScriptURL(
        &self,
        cx: &mut js::context::JSContext,
        input: DOMString,
        arguments: Vec<HandleValue>,
    ) -> Fallible<DomRoot<TrustedScriptURL>> {
        self.create_trusted_type(
            cx,
            TrustedType::TrustedScriptURL,
            input,
            arguments,
            |cx, data_string| TrustedScriptURL::new(cx, data_string, &self.global()),
        )
    }

    /// <https://w3c.github.io/trusted-types/dist/spec/#dom-trustedtypepolicy-createparseroptions>
    fn CreateParserOptions(
        &self,
        cx: &mut JSContext,
        options: &SetHTMLUnsafeOptions,
        arguments: Vec<HandleValue>,
    ) -> Fallible<DomRoot<TrustedHTMLParserOptions>> {
        let global = self.global();
        let window = global.as_window();
        let options = ParserOptions {
            sanitizer: options.sanitizer.clone(),
            run_scripts: options.runScripts,
        };
        let Some(options) = self.parser_options(cx, window, &options, arguments)? else {
            return Err(Type(c"The policy allowed no options".to_owned()));
        };
        Ok(TrustedHTMLParserOptions::new(cx, window, options))
    }
}
