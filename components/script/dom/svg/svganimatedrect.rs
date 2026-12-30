/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::codegen::GenericBindings::DOMRectBinding::DOMRectMethods;
use script_bindings::codegen::GenericBindings::SVGAnimatedRectBinding::SVGAnimatedRectMethods;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::{Dom, DomRoot};

use crate::dom::domrect::DOMRect;
use crate::dom::globalscope::GlobalScope;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedRect>
#[dom_struct]
pub(crate) struct SVGAnimatedRect {
    reflector_: Reflector,
    base_val: Dom<DOMRect>,
    anim_val: Dom<DOMRect>,
}

impl SVGAnimatedRect {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> DomRoot<Self> {
        let base_val = DOMRect::new(cx, global, x, y, width, height);
        let anim_val = DOMRect::new(cx, global, x, y, width, height);
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                base_val: Dom::from_ref(&*base_val),
                anim_val: Dom::from_ref(&*anim_val),
            }),
            global,
        )
    }

    pub(crate) fn update(&self, x: f64, y: f64, width: f64, height: f64) {
        self.base_val.SetX(x);
        self.base_val.SetY(y);
        self.base_val.SetWidth(width);
        self.base_val.SetHeight(height);
        self.anim_val.SetX(x);
        self.anim_val.SetY(y);
        self.anim_val.SetWidth(width);
        self.anim_val.SetHeight(height);
    }
}

impl SVGAnimatedRectMethods<crate::DomTypeHolder> for SVGAnimatedRect {
    fn BaseVal(&self) -> DomRoot<DOMRect> {
        DomRoot::from_ref(&*self.base_val)
    }

    fn AnimVal(&self) -> DomRoot<DOMRect> {
        DomRoot::from_ref(&*self.anim_val)
    }
}
