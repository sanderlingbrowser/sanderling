/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use rustc_hash::FxHashMap;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::serializable::Serializable;
use script_bindings::structuredclone::StructuredData;
use servo_base::id::{DomPointId, DomPointIndex};
use servo_constellation_traits::DomPoint;

use crate::dom::bindings::codegen::Bindings::DOMPointBinding::{DOMPointInit, DOMPointMethods};
use crate::dom::bindings::codegen::Bindings::DOMPointReadOnlyBinding::DOMPointReadOnlyMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::dompointreadonly::{DOMPointReadOnly, DOMPointWriteMethods};
use crate::dom::globalscope::GlobalScope;
use crate::dom::svg::svgpointlist::SVGPointList;

// http://dev.w3.org/csswg/geometry/Overview.html#dompoint
#[dom_struct]
pub(crate) struct DOMPoint {
    point: DOMPointReadOnly,
    /// Added for Sanderling: the list that this is in. Its attribute changes with this.
    list: MutNullableDom<SVGPointList>,
}

impl DOMPoint {
    fn new_inherited(x: f64, y: f64, z: f64, w: f64) -> DOMPoint {
        DOMPoint {
            point: DOMPointReadOnly::new_inherited(x, y, z, w),
            list: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
    ) -> DomRoot<DOMPoint> {
        Self::new_with_proto(cx, global, None, x, y, z, w)
    }

    fn new_with_proto(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
    ) -> DomRoot<DOMPoint> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(DOMPoint::new_inherited(x, y, z, w)),
            global,
            proto,
        )
    }

    pub(crate) fn new_from_init(
        cx: &mut JSContext,
        global: &GlobalScope,
        p: &DOMPointInit,
    ) -> DomRoot<DOMPoint> {
        DOMPoint::new(cx, global, p.x, p.y, p.z, p.w)
    }

    pub(crate) fn is_in_use(&self) -> bool {
        self.list.get().is_some()
    }

    pub(crate) fn set_list(&self, list: Option<&SVGPointList>) {
        self.list.set(list);
    }

    pub(crate) fn contents(&self) -> (f64, f64) {
        (self.X(), self.Y())
    }

    pub(crate) fn take_over(&self, _: &mut JSContext, (x, y): (f64, f64)) {
        self.point.SetX(x);
        self.point.SetY(y);
    }

    /// A script changes a number. That also counts for the list, unless that is animated.
    fn change(&self, cx: &mut JSContext, change: impl FnOnce(&DOMPointReadOnly)) {
        let Some(list) = self.list.get() else {
            return change(&self.point);
        };
        if list.check_writable().is_ok() {
            list.read(cx);
            change(&self.point);
            if self.is_in_use() {
                list.write(cx);
            }
        }
    }
}

impl DOMPointMethods<crate::DomTypeHolder> for DOMPoint {
    /// <https://drafts.csswg.org/geometry/#dom-dompointreadonly-dompointreadonly>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        x: f64,
        y: f64,
        z: f64,
        w: f64,
    ) -> Fallible<DomRoot<DOMPoint>> {
        Ok(DOMPoint::new_with_proto(cx, global, proto, x, y, z, w))
    }

    /// <https://drafts.csswg.org/geometry/#dom-dompoint-frompoint>
    fn FromPoint(cx: &mut JSContext, global: &GlobalScope, init: &DOMPointInit) -> DomRoot<Self> {
        Self::new_from_init(cx, global, init)
    }

    /// <https://dev.w3.org/csswg/geometry/Overview.html#dom-dompointreadonly-x>
    fn X(&self) -> f64 {
        self.point.X()
    }

    /// <https://dev.w3.org/csswg/geometry/Overview.html#dom-dompointreadonly-x>
    fn SetX(&self, cx: &mut JSContext, value: f64) {
        self.change(cx, |point| point.SetX(value));
    }

    /// <https://dev.w3.org/csswg/geometry/Overview.html#dom-dompointreadonly-y>
    fn Y(&self) -> f64 {
        self.point.Y()
    }

    /// <https://dev.w3.org/csswg/geometry/Overview.html#dom-dompointreadonly-y>
    fn SetY(&self, cx: &mut JSContext, value: f64) {
        self.change(cx, |point| point.SetY(value));
    }

    /// <https://dev.w3.org/csswg/geometry/Overview.html#dom-dompointreadonly-z>
    fn Z(&self) -> f64 {
        self.point.Z()
    }

    /// <https://dev.w3.org/csswg/geometry/Overview.html#dom-dompointreadonly-z>
    fn SetZ(&self, value: f64) {
        self.point.SetZ(value);
    }

    /// <https://dev.w3.org/csswg/geometry/Overview.html#dom-dompointreadonly-w>
    fn W(&self) -> f64 {
        self.point.W()
    }

    /// <https://dev.w3.org/csswg/geometry/Overview.html#dom-dompointreadonly-w>
    fn SetW(&self, value: f64) {
        self.point.SetW(value);
    }
}

impl Serializable<crate::DomTypeHolder> for DOMPoint {
    type Index = DomPointIndex;
    type Data = DomPoint;

    fn serialize(&self, _no_gc: &NoGC) -> Result<(DomPointId, Self::Data), ()> {
        let serialized = DomPoint {
            x: self.X(),
            y: self.Y(),
            z: self.Z(),
            w: self.W(),
        };
        Ok((DomPointId::new(), serialized))
    }

    fn deserialize(
        cx: &mut JSContext,
        owner: &GlobalScope,
        serialized: Self::Data,
    ) -> Result<DomRoot<Self>, ()> {
        Ok(Self::new(
            cx,
            owner,
            serialized.x,
            serialized.y,
            serialized.z,
            serialized.w,
        ))
    }

    fn serialized_storage<'a>(
        data: StructuredData<'a, '_>,
    ) -> &'a mut Option<FxHashMap<DomPointId, Self::Data>> {
        match data {
            StructuredData::Reader(reader) => &mut reader.points,
            StructuredData::Writer(writer) => &mut writer.points,
        }
    }
}
