/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::ffi::CString;
use std::ops::ControlFlow;
use std::ptr::NonNull;
use std::sync::LazyLock;

use cssparser::{Parser, ToCss as _};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::{
    ConversionResult, FromJSValConvertible, ToJSValConvertible, jsstr_to_string,
};
use js::gc::{HandleValue, RootedVec};
use js::jsapi::{Heap, JS_GetProperty, JS_GetPropertyById, JSITER_OWNONLY, JSObject};
use js::jsval::{ObjectValue, UndefinedValue};
use js::rust::{
    ForOfIterationFailure, HandleObject, IdVector, IntoHandle, IntoMutableHandle, for_of,
};
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::KeyframeEffectBinding::{
    BaseKeyframe, CompositeOperation, CompositeOperationOrAuto,
};
use script_bindings::codegen::GenericBindings::AnimationEffectBinding::OptionalEffectTiming;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::codegen::GenericUnionTypes::UnrestrictedDoubleOrKeyframeEffectOptions;
use script_bindings::conversions::StringificationBehavior;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::js::{
    GetPropertyKeys, JS_DefineProperty, JS_IdToValue, JS_NewObject, PropertyFlags,
};
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use servo_arc::Arc as ServoArc;
use style::animation::AnimationSetKey;
use style::computed_values::animation_composition::single_value::T as AnimationComposition;
use style::parser::ParserContext;
use style::properties::generated::PropertyDeclaration;
use style::properties::{
    Importance, LonghandId, NonCustomPropertyId, PropertyDeclarationBlock, PropertyId,
    SourcePropertyDeclaration,
};
use style::selector_parser::PseudoElement;
use style::stylesheets::CssRuleType;
use style::stylesheets::keyframes_rule::KeyframesAnimation;
use style_traits::{CssWriter, ParsingMode, ToCss};

use crate::css::css::parser_context_for_document;
use crate::dom::Document;
use crate::dom::animationeffect::AnimationEffect;
use crate::dom::bindings::codegen::Bindings::KeyframeEffectBinding::{
    BaseComputedKeyframe, KeyframeEffectMethods,
};
use crate::dom::bindings::codegen::UnionTypes::UnrestrictedDoubleOrString;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::element::Element;
use crate::dom::node::Node;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/web-animations-1/#keyframeeffect>
#[dom_struct]
pub(crate) struct KeyframeEffect {
    animationeffect: AnimationEffect,

    /// <https://drafts.csswg.org/web-animations-1/#effect-target-target-element>
    // FIXME: Store a target pseudo-selector
    // to fully match the concept of the effect target
    //
    // https://drafts.csswg.org/web-animations-1/#effect-target-target-pseudo-selector
    // https://drafts.csswg.org/web-animations-1/#keyframe-effect-effect-target.
    target_element: MutNullableDom<Element>,

    /// `::before` or `::after`, if the effect is on one of them.
    #[no_trace]
    pseudo_element: Cell<Option<PseudoElement>>,

    composite: Cell<CompositeOperation>,

    /// <https://drafts.csswg.org/web-animations-1/#keyframe>
    keyframes: DomRefCell<Vec<Keyframe>>,
}

impl KeyframeEffect {
    pub(crate) fn new_inherited(window: &Window) -> Self {
        Self {
            animationeffect: AnimationEffect::new_inherited(window),
            target_element: Default::default(),
            pseudo_element: Default::default(),
            composite: Cell::new(CompositeOperation::Replace),
            keyframes: Default::default(),
        }
    }

    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(cx, Box::new(Self::new_inherited(window)), window, proto)
    }

    pub(crate) fn target(&self) -> Option<DomRoot<Element>> {
        self.target_element.get()
    }

    /// The box that this is about, for the style threads.
    pub(crate) fn key(&self) -> Option<AnimationSetKey> {
        let node = self.target()?.upcast::<Node>().to_opaque();
        Some(AnimationSetKey::new(node, self.pseudo_element.get()))
    }

    pub(crate) fn composition(&self) -> AnimationComposition {
        match self.composite.get() {
            CompositeOperation::Replace => AnimationComposition::Replace,
            CompositeOperation::Add => AnimationComposition::Add,
            CompositeOperation::Accumulate => AnimationComposition::Accumulate,
        }
    }

    /// The names of the properties in the keyframes, as stylesheets write them.
    pub(crate) fn property_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for keyframe in self.keyframes.borrow().iter() {
            for declaration in &keyframe.declarations {
                let name = declaration.property_id.to_css_string();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        names
    }

    /// The keyframes in the form that the style threads use.
    pub(crate) fn keyframes_for_style(&self, document: &Document) -> KeyframesAnimation {
        let keyframes = self.keyframes.borrow();
        let offsets = computed_offsets(&keyframes);
        let url = document.url().into_url().into();
        let mut context =
            parser_context_for_document(document, CssRuleType::Style, ParsingMode::DEFAULT, &url);
        let lock = document.style_shared_author_lock();
        let blocks = keyframes
            .iter()
            .zip(offsets)
            .map(|(keyframe, offset)| {
                let mut block = PropertyDeclarationBlock::new();
                let mut add = |property: LonghandId, value: &str| {
                    if let Some(declaration) =
                        parse_single_property_declaration(property.into(), value, &mut context)
                    {
                        for declaration in declaration.block.declarations() {
                            block.push(declaration.clone(), Importance::Normal);
                        }
                    }
                };
                add(
                    LonghandId::AnimationTimingFunction,
                    &keyframe.easing_function.str(),
                );
                let composition = match keyframe.composite {
                    CompositeOperationOrAuto::Replace => Some("replace"),
                    CompositeOperationOrAuto::Add => Some("add"),
                    CompositeOperationOrAuto::Accumulate => Some("accumulate"),
                    CompositeOperationOrAuto::Auto => None,
                };
                if let Some(composition) = composition {
                    add(LonghandId::AnimationComposition, composition);
                }
                for declaration in &keyframe.declarations {
                    for declaration in declaration.block.declarations() {
                        block.push(declaration.clone(), Importance::Normal);
                    }
                }
                (offset as f32, ServoArc::new(lock.wrap(block)))
            })
            .collect();
        KeyframesAnimation::from_script(blocks, &lock.read())
    }

    fn changed(&self, cx: &mut JSContext) {
        if let Some(animation) = self.upcast::<AnimationEffect>().animation() {
            animation.effect_changed(cx, true);
        }
    }

    /// Takes the effect away from its element for now.
    fn remove_from_target(&self, cx: &mut JSContext) {
        if let Some(animation) = self.upcast::<AnimationEffect>().animation() {
            self.upcast::<AnimationEffect>()
                .window()
                .Document()
                .animation_manager()
                .remove_scripted_effect(cx.no_gc(), &animation);
        }
    }
}

/// <https://drafts.csswg.org/web-animations-1/#compute-missing-keyframe-offsets>
fn computed_offsets(keyframes: &[Keyframe]) -> Vec<f64> {
    let mut offsets: Vec<_> = keyframes
        .iter()
        .map(|keyframe| keyframe.offset.map(|offset| *offset))
        .collect();
    let count = offsets.len();
    if let Some(last) = offsets.last_mut() {
        last.get_or_insert(1.);
    }
    if count > 1 {
        offsets[0].get_or_insert(0.);
    }
    let mut result: Vec<f64> = Vec::with_capacity(count);
    for index in 0..count {
        let offset = offsets[index].unwrap_or_else(|| {
            // The first and the last have one, so there is always one on both sides.
            let distance = offsets[index..].iter().position(Option::is_some).unwrap();
            let (before, after) = (result[index - 1], offsets[index + distance].unwrap());
            before + (after - before) / (distance + 1) as f64
        });
        result.push(offset);
    }
    result
}

impl KeyframeEffectMethods<crate::DomTypeHolder> for KeyframeEffect {
    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-keyframeeffect>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        target: Option<&Element>,
        keyframes: *mut JSObject,
        options: UnrestrictedDoubleOrKeyframeEffectOptions,
    ) -> Fallible<DomRoot<KeyframeEffect>> {
        // Step 1. Create a new KeyframeEffect object, effect.
        let effect = KeyframeEffect::new_with_proto(cx, window, proto);

        // Step 2. Set the target element of effect to target.
        effect.target_element.set(target);

        // Step 4. Let timing input be the result corresponding to the first matching
        // condition below:
        let timing = match options {
            UnrestrictedDoubleOrKeyframeEffectOptions::KeyframeEffectOptions(options) => {
                // Step 3. Set the target pseudo-selector to the result corresponding to
                // the first matching condition below:
                if let Some(name) = &options.pseudoElement {
                    let pseudo_element = match &*name.str() {
                        "::before" | ":before" => PseudoElement::Before,
                        "::after" | ":after" => PseudoElement::After,
                        _ => return Err(Error::Syntax(None)),
                    };
                    effect.pseudo_element.set(Some(pseudo_element));
                }
                // Step 6. If options is a KeyframeEffectOptions object, assign the composite property of
                // effect to the corresponding value from options.
                effect.composite.set(options.composite);
                let timing = &options.parent;
                OptionalEffectTiming {
                    delay: Some(timing.delay),
                    direction: Some(timing.direction),
                    duration: Some(match &timing.duration {
                        UnrestrictedDoubleOrString::UnrestrictedDouble(duration) => {
                            UnrestrictedDoubleOrString::UnrestrictedDouble(*duration)
                        },
                        UnrestrictedDoubleOrString::String(duration) => {
                            UnrestrictedDoubleOrString::String(duration.clone())
                        },
                    }),
                    easing: Some(timing.easing.clone()),
                    endDelay: Some(timing.endDelay),
                    fill: Some(timing.fill),
                    iterationStart: Some(timing.iterationStart),
                    iterations: Some(timing.iterations),
                }
            },
            UnrestrictedDoubleOrKeyframeEffectOptions::UnrestrictedDouble(duration) => {
                OptionalEffectTiming {
                    duration: Some(UnrestrictedDoubleOrString::UnrestrictedDouble(duration)),
                    ..OptionalEffectTiming::empty()
                }
            },
        };

        // Step 5. Call the procedure to update the timing properties of an animation effect of
        // effect from timing input.
        // If that procedure causes an exception to be thrown, propagate the exception and abort this procedure.
        effect
            .upcast::<AnimationEffect>()
            .update_the_timing_properties(&timing)?;

        // Step 7. Initialize the set of keyframes by performing the procedure defined for setKeyframes()
        // passing keyframes as the input.
        effect.SetKeyframes(cx, keyframes)?;

        Ok(effect)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-target>
    fn GetTarget(&self) -> Option<DomRoot<Element>> {
        self.target()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-target>
    fn SetTarget(&self, cx: &mut JSContext, target: Option<&Element>) {
        self.remove_from_target(cx);
        self.target_element.set(target);
        self.changed(cx);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-pseudoelement>
    fn GetPseudoElement(&self) -> Option<DOMString> {
        self.pseudo_element
            .get()
            .map(|pseudo_element| DOMString::from(pseudo_element.to_css_string()))
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-composite>
    fn Composite(&self) -> CompositeOperation {
        self.composite.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-composite>
    fn SetComposite(&self, cx: &mut JSContext, composite: CompositeOperation) {
        self.composite.set(composite);
        self.changed(cx);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-getkeyframes>
    fn GetKeyframes(
        &self,
        cx: &mut JSContext,
        result: &mut RootedVec<'_, Box<Heap<*mut JSObject>>>,
    ) -> Fallible<()> {
        let window = self.upcast::<AnimationEffect>().window();

        // Step 1. Let result be an empty sequence of objects.
        debug_assert!(result.is_empty());

        // Step 2. Let keyframes be one of the following:
        // If this keyframe effect is associated with a CSSAnimation, and its keyframes have not been replaced
        // by a successful call to setKeyframes(),
        // the computed keyframes for this keyframe effect.
        // Otherwise,
        // the result of applying the procedure compute missing keyframe offsets to the keyframes for this keyframe effect.
        let keyframes = self.keyframes.borrow();
        let offsets = computed_offsets(&keyframes);

        // Step 3. For each keyframe in keyframes perform the following steps:
        for (keyframe, offset) in keyframes.iter().zip(offsets) {
            // Step 3.1 Initialize a dictionary object, output keyframe, using the following definition:
            // TODO Step 3.2 Set the offset, computedOffset, easing, and composite members of output keyframe
            // to the respective keyframe offset, computed keyframe offset, keyframe-specific easing function,
            // and keyframe-specific composite operation values of keyframe.
            let base_keyframe = BaseComputedKeyframe {
                composite: keyframe.composite,
                offset: keyframe.offset,
                computedOffset: Some(Finite::wrap(offset)),
                easing: keyframe.easing_function.clone(),
            };
            rooted!(&in(cx) let mut output_keyframe = JS_NewObject(cx, None));
            base_keyframe.to_jsobject(cx, output_keyframe.handle_mut());

            // Step 3.3 For each animation property-value pair declaration in keyframe, perform the following steps:
            for property_value_pair in &keyframe.declarations {
                debug_assert!(property_value_pair.property_id.is_animatable());

                // Step 3.3.1 Let property name be the result of applying the animation property name to IDL attribute
                // name algorithm to the property name of declaration.
                let mut property_name = String::new();
                let mut writer = CssWriter::new(&mut property_name);
                if property_value_pair.property_id.to_css(&mut writer).is_err() {
                    continue;
                }
                let property_name = animation_property_name_to_idl_attribute_name(&property_name);

                // Step 3.3.2 Let IDL value be the result of serializing the property value of declaration
                // by passing declaration to the algorithm to serialize a CSS value [CSSOM].
                let mut value_string = String::new();
                let is_single_value_value_to_css = {
                    let mut layout = window.layout_mut();
                    property_value_pair.block.single_value_to_css(
                        &property_value_pair.property_id,
                        &mut value_string,
                        None,
                        layout.stylist_mut(),
                    )
                };
                if is_single_value_value_to_css.is_err() {
                    continue;
                }

                // Step 3.3.3 Let value be the result of converting IDL value to an ECMAScript String value.
                rooted!(&in(cx) let mut value = UndefinedValue());
                value_string.to_jsval(cx, value.handle_mut());

                // Step 3.3.4 Call the [[DefineOwnProperty]] internal method on output keyframe with property
                // name property name, Property Descriptor { [[Writable]]: true, [[Enumerable]]: true, [[Configurable]]:
                // true, [[Value]]: value } and Boolean flag false.
                let Ok(property_name) = CString::new(property_name) else {
                    continue;
                };

                let success = JS_DefineProperty(
                    cx,
                    output_keyframe.handle(),
                    &property_name,
                    value.handle(),
                    PropertyFlags::ENUMERABLE |
                        PropertyFlags::WRITABLE |
                        PropertyFlags::CONFIGURABLE,
                );
                if !success {
                    if cfg!(debug_assertions) {
                        unreachable!("Setting a property on output_keyframe should never fail");
                    }
                    return Err(Error::Operation(None));
                }
            }

            // Step 3.4 Append output keyframe to result.
            result.push(Heap::boxed(output_keyframe.get()))
        }

        // Step 4. Return result.
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-setkeyframes>
    fn SetKeyframes(&self, cx: &mut JSContext, keyframes: *mut JSObject) -> ErrorResult {
        // > This effect’s set of keyframes is replaced with the result of performing the procedure to
        // > process a keyframes argument. If that procedure throws an exception, this effect’s
        // > keyframes are not modified.
        let document = self.upcast::<AnimationEffect>().window().Document();
        let keyframes = process_a_keyframes_argument(cx, &document, keyframes)?;
        *self.keyframes.safe_borrow_mut(cx.no_gc()) = keyframes;
        self.changed(cx);
        Ok(())
    }
}

/// <https://drafts.csswg.org/web-animations-1/#process-a-keyframes-argument>
fn process_a_keyframes_argument(
    cx: &mut JSContext,
    document: &Document,
    keyframes: *mut JSObject,
) -> Fallible<Vec<Keyframe>> {
    // Step 1. If object is null, return an empty sequence of keyframes.
    if keyframes.is_null() {
        return Ok(Vec::new());
    }

    // Step 2. Let processed keyframes be an empty sequence of keyframes.

    // Step 3. Let method be the result of GetMethod(object, @@iterator).
    // Step 4. Check the completion record of method.
    // Step 5. Perform the steps corresponding to the first matching condition below:
    rooted!(&in(cx) let iterable = ObjectValue(keyframes));
    let mut keyframes = Vec::new();
    let result = for_of(cx, iterable.handle(), |cx, iterator_element| {
        // Step 5.3.4 Let nextItem be IteratorValue(next).
        // Step 5.3.5 Check the completion record of nextItem.
        // Note: This happens inside the "for_of" call.

        // Step 5.3.6 If Type(nextItem) is not Undefined, Null or Object, then throw a TypeError
        // and abort these steps.
        if !iterator_element.is_null_or_undefined() && !iterator_element.is_object() {
            return Err(ForOfIterationFailure::Other(Error::Type(
                c"Keyframe must be an object, null or undefined".to_owned(),
            )));
        }

        // Step 5.3.7 Append to processed keyframes the result of running the procedure to process a
        // keyframe-like object passing nextItem as the keyframe input with the allow lists flag set to false.
        keyframes.push(process_a_keyframe_like_object(
            cx,
            document,
            iterator_element,
        )?);

        Ok(ControlFlow::Continue(()))
    });
    match result {
        Ok(()) => {
            // Step 6. If processed keyframes is not loosely sorted by offset, throw a TypeError.
            // Step 7. The same for offsets that are not between 0 and 1.
            let mut last = 0.;
            for offset in keyframes.iter().filter_map(|keyframe| keyframe.offset) {
                if !(last..=1.).contains(&*offset) {
                    return Err(Error::Type(
                        c"Offsets must be between 0 and 1, in ascending order".to_owned(),
                    ));
                }
                last = *offset;
            }
            for keyframe in &keyframes {
                check_easing(document, &keyframe.easing_function)?;
            }
            Ok(keyframes)
        },
        Err(ForOfIterationFailure::ValueIsNotIterable) => {
            process_property_indexed_keyframes(cx, document, iterable.handle())
        },
        Err(ForOfIterationFailure::JSFailed) => Err(Error::JSFailed),
        Err(ForOfIterationFailure::Other(error)) => Err(error),
    }
}

/// Step 8 of <https://drafts.csswg.org/web-animations-1/#process-a-keyframes-argument>
fn check_easing(document: &Document, easing: &DOMString) -> ErrorResult {
    let url = document.url().into_url().into();
    let mut context =
        parser_context_for_document(document, CssRuleType::Style, ParsingMode::DEFAULT, &url);
    let property = LonghandId::AnimationTimingFunction.into();
    match parse_single_property_declaration(property, &easing.str(), &mut context) {
        Some(_) => Ok(()),
        None => Err(Error::Type(c"\"easing\" is not valid".to_owned())),
    }
}

/// Reads keyframes in the form `{ opacity: [0, 1], offset: [0, 0.8], easing: "ease-in" }`.
///
/// "Otherwise" in step 5 of
/// <https://drafts.csswg.org/web-animations-1/#process-a-keyframes-argument>
fn process_property_indexed_keyframes(
    cx: &mut JSContext,
    document: &Document,
    input: HandleValue,
) -> Fallible<Vec<Keyframe>> {
    rooted!(&in(cx) let object = input.to_object());
    let offsets = get_list(cx, object.handle(), c"offset")?;
    let easings = get_list(cx, object.handle(), c"easing")?;
    let composites = get_list(cx, object.handle(), c"composite")?;

    let url = document.url().into_url().into();
    let mut context =
        parser_context_for_document(document, CssRuleType::Style, ParsingMode::DEFAULT, &url);
    let mut keyframes: Vec<(f64, Keyframe)> = Vec::new();
    for (property, values) in get_property_values(cx, object.handle())? {
        let count = values.len();
        for (index, value) in values.into_iter().enumerate() {
            let offset = match count {
                1 => 1.,
                _ => index as f64 / (count - 1) as f64,
            };
            let place = match keyframes
                .binary_search_by(|(other, _)| other.total_cmp(&offset))
            {
                Ok(place) => place,
                Err(place) => {
                    let keyframe = Keyframe {
                        offset: None,
                        easing_function: DOMString::from_static("linear"),
                        composite: CompositeOperationOrAuto::Auto,
                        declarations: Vec::new(),
                    };
                    keyframes.insert(place, (offset, keyframe));
                    place
                },
            };
            let declaration = value.and_then(|value| {
                parse_single_property_declaration(property, &value.str(), &mut context)
            });
            keyframes[place].1.declarations.extend(declaration);
        }
    }

    let mut last = 0.;
    for (index, (computed_offset, keyframe)) in keyframes.iter_mut().enumerate() {
        keyframe.offset = Some(Finite::wrap(*computed_offset));
        if !offsets.is_empty() {
            keyframe.offset = None;
            if let Some(Some(offset)) = offsets.get(index) {
                let offset = offset.str().trim().parse::<f64>().unwrap_or(f64::NAN);
                if !(last..=1.).contains(&offset) {
                    return Err(Error::Type(
                        c"Offsets must be between 0 and 1, in ascending order".to_owned(),
                    ));
                }
                last = offset;
                keyframe.offset = Some(Finite::wrap(offset));
            }
        }
        if !easings.is_empty() &&
            let Some(easing) = &easings[index % easings.len()]
        {
            check_easing(document, easing)?;
            keyframe.easing_function = easing.clone();
        }
        if !composites.is_empty() &&
            let Some(composite) = &composites[index % composites.len()]
        {
            keyframe.composite = match &*composite.str() {
                "replace" => CompositeOperationOrAuto::Replace,
                "add" => CompositeOperationOrAuto::Add,
                "accumulate" => CompositeOperationOrAuto::Accumulate,
                "auto" => CompositeOperationOrAuto::Auto,
                _ => return Err(Error::Type(c"\"composite\" is not valid".to_owned())),
            };
        }
    }
    Ok(keyframes.into_iter().map(|(_, keyframe)| keyframe).collect())
}

/// A value, or each of the values in a list, as text. `null` is `None`.
fn read_list(cx: &mut JSContext, value: HandleValue) -> Fallible<Vec<Option<DOMString>>> {
    let mut list = Vec::new();
    if value.is_undefined() {
        return Ok(list);
    }
    let read = |cx: &mut JSContext, value: HandleValue| {
        if value.is_null() {
            return Ok(None);
        }
        match DOMString::from_jsval(cx, value, StringificationBehavior::Default) {
            Ok(ConversionResult::Success(text)) => Ok(Some(text)),
            Ok(ConversionResult::Failure(_)) => {
                Err(Error::Type(c"Keyframe values must be texts".to_owned()))
            },
            Err(_) => Err(Error::JSFailed),
        }
    };
    if value.is_object() {
        let result = for_of(cx, value, |cx, item| {
            list.push(read(cx, item).map_err(ForOfIterationFailure::Other)?);
            Ok(ControlFlow::Continue(()))
        });
        match result {
            Ok(()) => return Ok(list),
            Err(ForOfIterationFailure::ValueIsNotIterable) => {},
            Err(ForOfIterationFailure::JSFailed) => return Err(Error::JSFailed),
            Err(ForOfIterationFailure::Other(error)) => return Err(error),
        }
    }
    Ok(vec![read(cx, value)?])
}

#[expect(unsafe_code)]
fn get_list(
    cx: &mut JSContext,
    object: HandleObject,
    name: &std::ffi::CStr,
) -> Fallible<Vec<Option<DOMString>>> {
    rooted!(&in(cx) let mut value = UndefinedValue());
    let is_read = unsafe {
        JS_GetProperty(
            cx.raw_cx(),
            object.into_handle(),
            name.as_ptr(),
            value.handle_mut().into_handle_mut(),
        )
    };
    if !is_read {
        return Err(Error::JSFailed);
    }
    read_list(cx, value.handle())
}

/// <https://drafts.csswg.org/web-animations-1/#keyframe>
#[derive(JSTraceable, MallocSizeOf)]
struct Keyframe {
    offset: Option<Finite<f64>>,
    easing_function: DOMString,
    composite: CompositeOperationOrAuto,
    declarations: Vec<KeyframePropertyDeclaration>,
}

#[derive(JSTraceable, MallocSizeOf)]
struct KeyframePropertyDeclaration {
    #[no_trace]
    property_id: PropertyId,
    /// The block is known to only contain declarations for `property_id`. There might
    /// be more than one value if `property_id` is a shorthand.
    #[no_trace]
    block: PropertyDeclarationBlock,
}

/// <https://drafts.csswg.org/web-animations-1/#process-a-keyframe-like-object>
fn process_a_keyframe_like_object(
    cx: &mut JSContext,
    document: &Document,
    keyframe_input: HandleValue,
) -> Fallible<Keyframe> {
    // Step 1. Run the procedure to convert an ECMAScript value to a dictionary type [WEBIDL] with keyframe input
    // as the ECMAScript value, and the dictionary type depending on the value of the allow lists flag as follows:
    // If allow lists is true,
    // Use the following dictionary type:
    //
    // dictionary BasePropertyIndexedKeyframe {
    //   (double? or sequence<double?>)                         offset = [];
    //   (DOMString or sequence<DOMString>)                     easing = [];
    //   (CompositeOperationOrAuto or sequence<CompositeOperationOrAuto>) composite = [];
    // };
    //
    // Otherwise,
    //     Use the following dictionary type:
    //
    //     dictionary BaseKeyframe {
    //       double?                  offset = null;
    //       DOMString                easing = "linear";
    //       CompositeOperationOrAuto composite = "auto";
    //     };
    //
    // Store the result of this procedure as keyframe output.
    //
    // Note: 'allow lists' is currently never true.
    // Use the following dictionary type:
    let Ok(keyframe_output) = BaseKeyframe::from_jsval(cx, keyframe_input, ()) else {
        return Err(Error::JSFailed);
    };
    let ConversionResult::Success(keyframe_output) = keyframe_output else {
        return Err(Error::Operation(None));
    };
    let mut keyframe_output = Keyframe {
        offset: keyframe_output.offset,
        easing_function: keyframe_output.easing,
        composite: keyframe_output.composite,
        declarations: Vec::new(),
    };

    // Step 2. If keyframe input is null or undefined, return keyframe output.
    if keyframe_input.is_null_or_undefined() {
        return Ok(keyframe_output);
    }

    // From Step 3 onwards our implementation diverges from the specification. The spec
    // wants us to build a list of animatable CSS properties and a list of properties on
    // the object, then compute the union between the two.
    //
    // Instead, we iterate over all properties on the object and then check if they correspond
    // to an animatable property.
    let urlextradata = document.url().into_url().into();
    let mut parser_context = parser_context_for_document(
        document,
        CssRuleType::Style,
        ParsingMode::DEFAULT,
        &urlextradata,
    );
    rooted!(&in(cx) let object = keyframe_input.to_object());

    // Steps 2 - 6 are in get_property_declarations
    keyframe_output.declarations =
        get_property_declarations(cx, object.handle(), &mut parser_context)?;

    // Step 7. Return keyframe output.
    Ok(keyframe_output)
}

/// Implements Step 2-6 of  <https://drafts.csswg.org/web-animations-1/#process-a-keyframe-like-object>.
fn get_property_declarations(
    cx: &mut JSContext,
    object: HandleObject,
    parser_context: &mut ParserContext<'_>,
) -> Fallible<Vec<KeyframePropertyDeclaration>> {
    // Parse the property value as a value for the given animatable CSS property.
    // The specification continues to treat the value as a plain string, but there's not much point.
    Ok(get_property_values(cx, object)?
        .into_iter()
        .filter_map(|(property, mut values)| {
            let value = values.pop()??;
            parse_single_property_declaration(property, &value.str(), parser_context)
        })
        .collect())
}

/// The CSS properties of the object that can be animated, with their values. There is more than one
/// value if the object has a list.
#[expect(unsafe_code)]
fn get_property_values(
    cx: &mut JSContext,
    object: HandleObject,
) -> Fallible<Vec<(NonCustomPropertyId, Vec<Option<DOMString>>)>> {
    // The spec tells us to iterate over all animatable properties and see if they're defined
    // on the object. Instead we can iterate over the own properties of the object and see
    // if they're animated properties, that's easier.
    let mut ids = IdVector::new(cx);
    if !GetPropertyKeys(cx, object, JSITER_OWNONLY, ids.handle_mut()) {
        return Ok(Vec::new());
    }

    let mut properties = Vec::with_capacity(ids.len());
    for id in ids.iter() {
        rooted!(&in(cx) let id = *id);

        // See if the id for the current property on the object represents a animatable CSS property.
        if !id.is_string() {
            continue;
        }
        rooted!(&in(cx) let mut key_value = UndefinedValue());
        if !JS_IdToValue(cx, id.handle().get(), key_value.handle_mut()) {
            continue;
        }
        rooted!(&in(cx) let js_string = key_value.to_string());
        let Some(js_string) = NonNull::new(js_string.get()) else {
            continue;
        };
        let property_name = unsafe { jsstr_to_string(cx, js_string) };

        let Some(property_id) = lookup_css_property_by_idl_attribute_name(&property_name) else {
            continue;
        };
        debug_assert!(property_id.is_animatable());

        // Step 6.1 Let raw value be the result of calling the [[Get]] internal method on keyframe input,
        // with property name as the property key and keyframe input as the receiver.
        // Step 6.2 Check the completion record of raw value.
        rooted!(&in(cx) let mut property_value = UndefinedValue());
        if !unsafe {
            JS_GetPropertyById(
                cx.raw_cx(),
                object.into_handle(),
                id.handle().into_handle(),
                property_value.handle_mut().into_handle_mut(),
            )
        } {
            return Err(Error::JSFailed);
        }

        // Step 6.3 Convert raw value to a DOMString or to a sequence of DOMStrings property values.
        let values = read_list(cx, property_value.handle())?;
        if !values.is_empty() {
            properties.push((property_id, values));
        }
    }

    Ok(properties)
}

/// Parses `input` as a value for `property`, returning `None` on failure.
fn parse_single_property_declaration(
    property: NonCustomPropertyId,
    input: &str,
    parser_context: &mut ParserContext<'_>,
) -> Option<KeyframePropertyDeclaration> {
    let mut declaration = SourcePropertyDeclaration::default();
    let mut parser = Parser::new(input);

    // TODO: Consider reporting parse errors somewhere useful, like the devtools console.
    parser
        .parse_entirely(|parser| {
            PropertyDeclaration::parse_into(
                &mut declaration,
                PropertyId::NonCustom(property),
                parser_context,
                parser,
            )
        })
        .ok()?;

    let mut block = PropertyDeclarationBlock::new();
    block.extend(declaration.drain(), Importance::Normal);

    Some(KeyframePropertyDeclaration {
        property_id: PropertyId::NonCustom(property),
        block,
    })
}

/// This is the inverse of <https://drafts.csswg.org/web-animations-1/#animation-property-name-to-idl-attribute-name>.
fn lookup_css_property_by_idl_attribute_name(attribute_name: &str) -> Option<NonCustomPropertyId> {
    // TODO: Step 1. If property follows the <custom-property-name> production, return property.

    // Step 2. If property refers to the CSS float property, return the string "cssFloat".
    if attribute_name == "cssFloat" {
        return Some(LonghandId::Float.into());
    }

    // Step 3. If property refers to the CSS offset property, return the string "cssOffset".
    // NOTE: "offset" is not supported yet.

    // Step 4. Otherwise, return the result of applying the CSS property to IDL attribute algorithm
    // [CSSOM] to property.
    static IDL_ATTRIBUTE_TO_ANIMATED_PROPERTY_LOOKUP_TABLE: LazyLock<
        FxHashMap<String, NonCustomPropertyId>,
    > = LazyLock::new(|| {
        log::debug!("Initializing map from IDL attribute names to CSS properties");

        NonCustomPropertyId::iter()
            .filter(|non_custom_property| non_custom_property.is_animatable())
            .filter(|non_custom_property| {
                non_custom_property
                    .to_property_id()
                    .enabled_for_all_content()
            })
            .map(|non_custom_property| {
                let idl_attribute_name =
                    animation_property_name_to_idl_attribute_name(non_custom_property.name());
                (idl_attribute_name, non_custom_property)
            })
            .collect()
    });
    IDL_ATTRIBUTE_TO_ANIMATED_PROPERTY_LOOKUP_TABLE
        .get(attribute_name)
        .copied()
}

/// <https://drafts.csswg.org/web-animations-1/#animation-property-name-to-idl-attribute-name>
///
/// # Panics
/// Panics when the property name is empty or consists only of `-` characters.
/// In general it is assumed that `property_name` is a CSS property.
fn animation_property_name_to_idl_attribute_name(property_name: &str) -> String {
    let mut idl_attribute_name = String::with_capacity(property_name.len());

    let mut chunks = property_name.split('-');
    let Some(first_chunk) = chunks.next() else {
        unreachable!("CSS property name should not consist only of dashes");
    };
    idl_attribute_name.push_str(first_chunk);
    for chunk in chunks {
        let mut characters = chunk.chars();
        let Some(to_capitalize) = characters.next() else {
            continue;
        };
        idl_attribute_name.push(to_capitalize.to_ascii_uppercase());
        idl_attribute_name.push_str(characters.as_str());
    }

    idl_attribute_name
}
