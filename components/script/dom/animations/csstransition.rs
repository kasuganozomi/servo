/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::codegen::GenericBindings::CSSTransitionBinding::CSSTransitionMethods;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use style::animation::{AnimationSetKey, Transition as StyleTransition};

use crate::dom::animations::animation::Animation;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/css-transitions-2/#the-csstransition-interface>
#[dom_struct]
pub(crate) struct CSSTransition {
    animation: Animation,
    transition_property: DOMString,
}

impl CSSTransition {
    pub(crate) fn from_css_transition(
        cx: &mut JSContext,
        window: &Window,
        document: &Document,
        key: AnimationSetKey,
        css_trans: &StyleTransition,
        target: Option<&Element>,
    ) -> DomRoot<Self> {
        let prop = DOMString::from(css_trans.property_animation.property_id().name());
        let trans = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                animation: Animation::new_inherited(),
                transition_property: prop,
            }),
            window.upcast::<GlobalScope>(),
            None,
        );
        trans
            .animation
            .init_from_css_transition(cx, window, document, key, css_trans, target);
        trans
    }
}

impl CSSTransitionMethods<crate::DomTypeHolder> for CSSTransition {
    /// <https://drafts.csswg.org/css-transitions-2/#dom-csstransition-transitionproperty>
    fn TransitionProperty(&self) -> DOMString {
        self.transition_property.clone()
    }
}
