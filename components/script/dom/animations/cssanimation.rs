/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::codegen::GenericBindings::CSSAnimationBinding::CSSAnimationMethods;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use style::animation::{Animation as StyleAnimation, AnimationSetKey};

use crate::dom::animations::animation::Animation;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/css-animations-2/#the-cssanimation-interface>
#[dom_struct]
pub(crate) struct CSSAnimation {
    animation: Animation,
    animation_name: DOMString,
}

impl CSSAnimation {
    pub(crate) fn from_css_animation(
        cx: &mut JSContext,
        window: &Window,
        document: &Document,
        key: AnimationSetKey,
        css_anim: &StyleAnimation,
        target: Option<&Element>,
    ) -> DomRoot<Self> {
        let name = DOMString::from(&*css_anim.name);
        let anim = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                animation: Animation::new_inherited(),
                animation_name: name,
            }),
            window.upcast::<GlobalScope>(),
            None,
        );
        anim.animation
            .init_from_css_animation(cx, window, document, key, css_anim, target);
        anim
    }
}

impl CSSAnimationMethods<crate::DomTypeHolder> for CSSAnimation {
    /// <https://drafts.csswg.org/css-animations-2/#dom-cssanimation-animationname>
    fn AnimationName(&self) -> DOMString {
        self.animation_name.clone()
    }
}
