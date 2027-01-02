/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::local_name;
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use rustc_hash::FxHashMap;
use script_bindings::reflector::{reflect_dom_object, reflect_dom_object_with_proto};
use script_bindings::serializable::Serializable;
use script_bindings::structuredclone::StructuredData;
use servo_base::id::{DomRectId, DomRectIndex};
use servo_constellation_traits::DomRect;

use crate::dom::bindings::codegen::Bindings::DOMRectBinding::DOMRectMethods;
use crate::dom::bindings::codegen::Bindings::DOMRectReadOnlyBinding::{
    DOMRectInit, DOMRectReadOnlyMethods,
};
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::domrectreadonly::{DOMRectReadOnly, create_a_domrectreadonly_from_the_dictionary};
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::svg::svgelement::SVGElement;

#[dom_struct]
pub(crate) struct DOMRect {
    rect: DOMRectReadOnly,
    /// Added for Sanderling: the drawing whose attribute `viewBox` this is.
    view_box_of: MutNullableDom<SVGElement>,
}

impl DOMRect {
    fn new_inherited(x: f64, y: f64, width: f64, height: f64) -> DOMRect {
        DOMRect {
            rect: DOMRectReadOnly::new_inherited(x, y, width, height),
            view_box_of: Default::default(),
        }
    }

    pub(crate) fn set_view_box_of(&self, element: &SVGElement) {
        self.view_box_of.set(Some(element));
    }

    /// A script has changed a number.
    fn changed(&self, cx: &mut JSContext) {
        if let Some(element) = self.view_box_of.get() {
            let value = format!(
                "{} {} {} {}",
                self.X(),
                self.Y(),
                self.Width(),
                self.Height()
            );
            element
                .upcast::<Element>()
                .set_string_attribute(cx, &local_name!("viewBox"), value.into());
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> DomRoot<DOMRect> {
        Self::new_with_proto(cx, global, None, x, y, width, height)
    }

    fn new_with_proto(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> DomRoot<DOMRect> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(DOMRect::new_inherited(x, y, width, height)),
            global,
            proto,
        )
    }
}

impl DOMRectMethods<crate::DomTypeHolder> for DOMRect {
    /// <https://drafts.csswg.org/geometry/#dom-domrect-domrect>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> Fallible<DomRoot<DOMRect>> {
        Ok(DOMRect::new_with_proto(
            cx, global, proto, x, y, width, height,
        ))
    }

    // https://drafts.csswg.org/geometry/#dom-domrect-fromrect
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn FromRect(cx: &mut JSContext, global: &GlobalScope, other: &DOMRectInit) -> DomRoot<DOMRect> {
        let rect = create_a_domrectreadonly_from_the_dictionary(other);

        reflect_dom_object(cx, Box::new(Self {
                rect,
                view_box_of: Default::default(),
            }), global)
    }

    /// <https://drafts.csswg.org/geometry/#dom-domrect-x>
    fn X(&self) -> f64 {
        self.rect.X()
    }

    /// <https://drafts.csswg.org/geometry/#dom-domrect-x>
    fn SetX(&self, cx: &mut JSContext, value: f64) {
        self.rect.set_x(value);
        self.changed(cx);
    }

    /// <https://drafts.csswg.org/geometry/#dom-domrect-y>
    fn Y(&self) -> f64 {
        self.rect.Y()
    }

    /// <https://drafts.csswg.org/geometry/#dom-domrect-y>
    fn SetY(&self, cx: &mut JSContext, value: f64) {
        self.rect.set_y(value);
        self.changed(cx);
    }

    /// <https://drafts.csswg.org/geometry/#dom-domrect-width>
    fn Width(&self) -> f64 {
        self.rect.Width()
    }

    /// <https://drafts.csswg.org/geometry/#dom-domrect-width>
    fn SetWidth(&self, cx: &mut JSContext, value: f64) {
        self.rect.set_width(value);
        self.changed(cx);
    }

    /// <https://drafts.csswg.org/geometry/#dom-domrect-height>
    fn Height(&self) -> f64 {
        self.rect.Height()
    }

    /// <https://drafts.csswg.org/geometry/#dom-domrect-height>
    fn SetHeight(&self, cx: &mut JSContext, value: f64) {
        self.rect.set_height(value);
        self.changed(cx);
    }
}

impl Serializable<crate::DomTypeHolder> for DOMRect {
    type Index = DomRectIndex;
    type Data = DomRect;

    fn serialize(&self, _no_gc: &NoGC) -> Result<(DomRectId, Self::Data), ()> {
        let serialized = DomRect {
            x: self.X(),
            y: self.Y(),
            width: self.Width(),
            height: self.Height(),
        };
        Ok((DomRectId::new(), serialized))
    }

    fn deserialize(
        cx: &mut JSContext,
        owner: &GlobalScope,
        serialized: Self::Data,
    ) -> Result<DomRoot<Self>, ()>
    where
        Self: Sized,
    {
        Ok(Self::new(
            cx,
            owner,
            serialized.x,
            serialized.y,
            serialized.width,
            serialized.height,
        ))
    }

    fn serialized_storage<'a>(
        data: StructuredData<'a, '_>,
    ) -> &'a mut Option<FxHashMap<DomRectId, Self::Data>> {
        match data {
            StructuredData::Reader(reader) => &mut reader.rects,
            StructuredData::Writer(writer) => &mut writer.rects,
        }
    }
}
