/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::AnimationBinding::{
    AnimationMethods, AnimationPlayState,
};
use script_bindings::codegen::GenericBindings::AnimationEffectBinding::{
    FillMode, PlaybackDirection,
};
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::inheritance::Castable;
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use style::animation::{
    Animation as StyleAnimation, AnimationSetKey, AnimationState as StyleAnimationState,
    ElementAnimationSet, KeyframesIterationState, Transition as StyleTransition,
};
use style::properties::longhands::animation_direction::computed_value::single_value::T as StyleDirection;
use style::properties::longhands::animation_fill_mode::computed_value::single_value::T as StyleFillMode;
use stylo_atoms::Atom;

use crate::dom::animationeffect::AnimationEffect;
use crate::dom::animations::cssanimation::CSSAnimation;
use crate::dom::animations::csstransition::CSSTransition;
use crate::dom::animations::keyframeeffect::KeyframeEffect;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::types::AnimationTimeline;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/web-animations-1/#animation>
#[dom_struct]
pub(crate) struct Animation {
    event_target: EventTarget,

    /// <https://drafts.csswg.org/web-animations-1/#timeline>
    timeline: MutNullableDom<AnimationTimeline>,

    /// <https://drafts.csswg.org/web-animations-1/#animation-associated-effect>
    associated_effect: MutNullableDom<AnimationEffect>,

    /// Optional binding to a live Stylo CSS `@keyframes` animation or transition in `DocumentAnimationSet`.
    css_document: MutNullableDom<Document>,
    #[no_trace]
    #[ignore_malloc_size_of = "stylo::animation::AnimationSetKey"]
    css_key: DomRefCell<Option<AnimationSetKey>>,
    #[no_trace]
    css_name: DomRefCell<Option<Atom>>,
    css_transition_prop: DomRefCell<Option<String>>,

    /// Animation identifier (`id` attribute).
    id: DomRefCell<DOMString>,

    /// Local Web Animations state (used when not backed by a live Stylo CSS animation/transition).
    start_time: Cell<Option<f64>>,
    current_time: Cell<Option<f64>>,
    playback_rate: Cell<f64>,
    play_state: Cell<AnimationPlayState>,
}

impl Animation {
    pub(crate) fn new_inherited() -> Self {
        Self {
            event_target: EventTarget::new_inherited(),
            timeline: Default::default(),
            associated_effect: Default::default(),
            css_document: Default::default(),
            css_key: DomRefCell::new(None),
            css_name: DomRefCell::new(None),
            css_transition_prop: DomRefCell::new(None),
            id: DomRefCell::new(DOMString::new()),
            start_time: Cell::new(None),
            current_time: Cell::new(Some(0.0)),
            playback_rate: Cell::new(1.0),
            play_state: Cell::new(AnimationPlayState::Running),
        }
    }

    fn new_with_proto(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(cx, Box::new(Self::new_inherited()), global, proto)
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        Self::new_with_proto(cx, global, None)
    }

    /// Collects all live `CSSAnimation` and `CSSTransition` instances from a Stylo
    /// `ElementAnimationSet` (shared across `Element.getAnimations`, `Document.getAnimations`,
    /// and `ShadowRoot.getAnimations`).
    pub(crate) fn collect_element_set_animations(
        cx: &mut JSContext,
        window: &Window,
        document: &Document,
        key: &AnimationSetKey,
        elem_set: &ElementAnimationSet,
        target: Option<&Element>,
        out: &mut Vec<DomRoot<Animation>>,
    ) {
        for css_anim in &elem_set.animations {
            if css_anim.state == StyleAnimationState::Canceled {
                continue;
            }
            let obj = CSSAnimation::from_css_animation(
                cx,
                window,
                document,
                key.clone(),
                css_anim,
                target,
            );
            out.push(DomRoot::from_ref(obj.upcast::<Animation>()));
        }
        for css_trans in &elem_set.transitions {
            if css_trans.state == StyleAnimationState::Canceled {
                continue;
            }
            let obj = CSSTransition::from_css_transition(
                cx,
                window,
                document,
                key.clone(),
                css_trans,
                target,
            );
            out.push(DomRoot::from_ref(obj.upcast::<Animation>()));
        }
    }

    /// Binds this `Animation` (base of `CSSAnimation`) to a live Stylo CSS `@keyframes` animation.
    pub(crate) fn init_from_css_animation(
        &self,
        cx: &mut JSContext,
        window: &Window,
        document: &Document,
        key: AnimationSetKey,
        css_anim: &StyleAnimation,
        target: Option<&Element>,
    ) {
        let timeline = document.Timeline();
        self.set_the_timeline(Some(timeline.upcast()));

        let effect = KeyframeEffect::new(cx, window);
        if let Some(el) = target {
            effect.set_target(Some(el));
        }
        let iterations = match css_anim.iteration_state {
            KeyframesIterationState::Infinite(_) => f64::INFINITY,
            KeyframesIterationState::Finite(_, max) => max,
        };
        let fill = match css_anim.fill_mode {
            StyleFillMode::None => FillMode::None,
            StyleFillMode::Forwards => FillMode::Forwards,
            StyleFillMode::Backwards => FillMode::Backwards,
            StyleFillMode::Both => FillMode::Both,
        };
        let dir = match css_anim.direction {
            StyleDirection::Normal => PlaybackDirection::Normal,
            StyleDirection::Reverse => PlaybackDirection::Reverse,
            StyleDirection::Alternate => PlaybackDirection::Alternate,
            StyleDirection::AlternateReverse => PlaybackDirection::Alternate_reverse,
        };
        effect.upcast::<AnimationEffect>().set_css_timing(
            css_anim.delay * 1000.0,
            css_anim.duration * 1000.0,
            iterations,
            fill,
            dir,
        );
        self.set_the_associated_effect(Some(effect.upcast()));
        self.css_document.set(Some(document));
        *self.css_key.borrow_mut() = Some(key);
        *self.css_name.borrow_mut() = Some(css_anim.name.clone());
    }

    /// Binds this `Animation` (base of `CSSTransition`) to a live Stylo CSS transition.
    pub(crate) fn init_from_css_transition(
        &self,
        cx: &mut JSContext,
        window: &Window,
        document: &Document,
        key: AnimationSetKey,
        css_trans: &StyleTransition,
        target: Option<&Element>,
    ) {
        let timeline = document.Timeline();
        self.set_the_timeline(Some(timeline.upcast()));

        let effect = KeyframeEffect::new(cx, window);
        if let Some(el) = target {
            effect.set_target(Some(el));
        }
        effect.upcast::<AnimationEffect>().set_css_timing(
            css_trans.delay * 1000.0,
            css_trans.property_animation.duration * 1000.0,
            1.0,
            FillMode::Backwards,
            PlaybackDirection::Normal,
        );
        self.set_the_associated_effect(Some(effect.upcast()));
        self.css_document.set(Some(document));
        *self.css_key.borrow_mut() = Some(key);
        *self.css_transition_prop.borrow_mut() =
            Some(css_trans.property_animation.property_id().name().into_owned());
    }

    fn with_css_anim<R>(&self, f: impl FnOnce(&Document, &StyleAnimation, f64) -> R) -> Option<R> {
        let doc = self.css_document.get()?;
        let key_ref = self.css_key.borrow();
        let key = key_ref.as_ref()?;
        let name = self.css_name.borrow();
        let name = name.as_ref()?;
        let now_s = doc.current_animation_timeline_value();
        let sets_arc = doc.animation_manager().sets();
        let sets = sets_arc.sets.read();
        let elem_set = sets.get(key)?;
        let anim = elem_set.animations.iter().find(|a| &a.name == name)?;
        Some(f(&doc, anim, now_s))
    }

    fn with_css_transition<R>(
        &self,
        f: impl FnOnce(&Document, &StyleTransition, f64) -> R,
    ) -> Option<R> {
        let doc = self.css_document.get()?;
        let key_ref = self.css_key.borrow();
        let key = key_ref.as_ref()?;
        let prop = self.css_transition_prop.borrow();
        let prop = prop.as_deref()?;
        let now_s = doc.current_animation_timeline_value();
        let sets_arc = doc.animation_manager().sets();
        let sets = sets_arc.sets.read();
        let elem_set = sets.get(key)?;
        let trans = elem_set
            .transitions
            .iter()
            .find(|t| t.property_animation.property_id().name() == prop)?;
        Some(f(&doc, trans, now_s))
    }

    fn mutate_css_anim(&self, f: impl FnOnce(&mut StyleAnimation, f64)) -> bool {
        let Some(doc) = self.css_document.get() else {
            return false;
        };
        let key_ref = self.css_key.borrow();
        let Some(key) = key_ref.as_ref() else {
            return false;
        };
        let name = self.css_name.borrow();
        let Some(name) = name.as_ref() else {
            return false;
        };
        let now_s = doc.current_animation_timeline_value();
        let sets_arc = doc.animation_manager().sets();
        let mut sets = sets_arc.sets.write();
        if let Some(elem_set) = sets.get_mut(key)
            && let Some(anim) = elem_set.animations.iter_mut().find(|a| &a.name == name)
        {
            f(anim, now_s);
            elem_set.dirty = true;
            return true;
        }
        false
    }

    fn mutate_css_transition(&self, f: impl FnOnce(&mut StyleTransition, f64)) -> bool {
        let Some(doc) = self.css_document.get() else {
            return false;
        };
        let key_ref = self.css_key.borrow();
        let Some(key) = key_ref.as_ref() else {
            return false;
        };
        let prop = self.css_transition_prop.borrow();
        let Some(prop) = prop.as_deref() else {
            return false;
        };
        let now_s = doc.current_animation_timeline_value();
        let sets_arc = doc.animation_manager().sets();
        let mut sets = sets_arc.sets.write();
        if let Some(elem_set) = sets.get_mut(key)
            && let Some(trans) = elem_set
                .transitions
                .iter_mut()
                .find(|t| t.property_animation.property_id().name() == prop)
        {
            f(trans, now_s);
            elem_set.dirty = true;
            return true;
        }
        false
    }

    fn css_current_time_ms(anim: &StyleAnimation, now_s: f64) -> Option<f64> {
        let completed_iters = match anim.iteration_state {
            KeyframesIterationState::Infinite(cur) => cur,
            KeyframesIterationState::Finite(cur, _) => cur,
        };
        let origin_s = anim.started_at - anim.delay;
        match anim.state {
            StyleAnimationState::Canceled => None,
            StyleAnimationState::Pending | StyleAnimationState::Running => {
                Some(((now_s - origin_s) * 1000.0).max(0.0))
            },
            StyleAnimationState::Paused(progress) => {
                Some(((completed_iters + progress) * anim.duration + anim.delay) * 1000.0)
            },
            StyleAnimationState::Finished => {
                let total_iters = match anim.iteration_state {
                    KeyframesIterationState::Finite(_, max) => max,
                    KeyframesIterationState::Infinite(cur) => cur,
                };
                Some((total_iters * anim.duration + anim.delay) * 1000.0)
            },
        }
    }

    fn css_transition_current_time_ms(trans: &StyleTransition, now_s: f64) -> Option<f64> {
        let origin_s = trans.start_time - trans.delay;
        let dur = trans.property_animation.duration;
        match trans.state {
            StyleAnimationState::Canceled => None,
            StyleAnimationState::Pending | StyleAnimationState::Running => {
                Some(((now_s - origin_s) * 1000.0).max(0.0))
            },
            StyleAnimationState::Paused(progress) => Some((progress * dur + trans.delay) * 1000.0),
            StyleAnimationState::Finished => Some((dur + trans.delay) * 1000.0),
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-set-the-timeline-of-an-animation>
    fn set_the_timeline(&self, timeline: Option<&AnimationTimeline>) {
        self.timeline.set(timeline);
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-set-the-associated-effect-of-an-animation>
    fn set_the_associated_effect(&self, effect: Option<&AnimationEffect>) {
        self.associated_effect.set(effect);
    }
}

impl AnimationMethods<crate::DomTypeHolder> for Animation {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        _object: Option<HandleObject>,
        effect: Option<&AnimationEffect>,
        timeline: Option<Option<&AnimationTimeline>>,
    ) -> DomRoot<Self> {
        let animation = Animation::new(cx, window.upcast());
        if let Some(timeline) = timeline.flatten() {
            animation.set_the_timeline(Some(timeline));
        } else {
            let document = window.document_unrooted(cx.no_gc());
            let timeline = document.Timeline();
            animation.set_the_timeline(Some(timeline.upcast()));
        }
        animation.set_the_associated_effect(effect);
        animation
    }

    fn Id(&self) -> DOMString {
        self.id.borrow().clone()
    }

    fn SetId(&self, id: DOMString) {
        *self.id.borrow_mut() = id;
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn GetEffect(&self) -> Option<DomRoot<AnimationEffect>> {
        self.associated_effect.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn SetEffect(&self, effect: Option<&AnimationEffect>) {
        self.set_the_associated_effect(effect);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation-effect-timeline-timeline>
    fn GetTimeline(&self) -> Option<DomRoot<AnimationTimeline>> {
        self.timeline.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation-effect-timeline-timeline>
    fn SetTimeline(&self, timeline: Option<&AnimationTimeline>) {
        self.set_the_timeline(timeline);
    }

    fn GetStartTime(&self) -> Option<Finite<f64>> {
        if let Some(st) = self.with_css_anim(|_, anim, _| {
            if matches!(anim.state, StyleAnimationState::Canceled) {
                None
            } else {
                Finite::new((anim.started_at - anim.delay) * 1000.0)
            }
        }) {
            return st;
        }
        if let Some(st) = self.with_css_transition(|_, trans, _| {
            if matches!(trans.state, StyleAnimationState::Canceled) {
                None
            } else {
                Finite::new((trans.start_time - trans.delay) * 1000.0)
            }
        }) {
            return st;
        }
        self.start_time.get().and_then(Finite::new)
    }

    fn SetStartTime(&self, value: Option<Finite<f64>>) {
        let v = value.map(|f| *f);
        if let Some(ms) = v {
            self.mutate_css_anim(|anim, _| {
                anim.started_at = (ms / 1000.0) + anim.delay;
            });
            self.mutate_css_transition(|trans, _| {
                trans.start_time = (ms / 1000.0) + trans.delay;
            });
        }
        self.start_time.set(v);
    }

    fn GetCurrentTime(&self) -> Option<Finite<f64>> {
        if let Some(ct) = self.with_css_anim(|_, anim, now_s| {
            Self::css_current_time_ms(anim, now_s).and_then(Finite::new)
        }) {
            return ct;
        }
        if let Some(ct) = self.with_css_transition(|_, trans, now_s| {
            Self::css_transition_current_time_ms(trans, now_s).and_then(Finite::new)
        }) {
            return ct;
        }
        self.current_time.get().and_then(Finite::new)
    }

    fn SetCurrentTime(&self, value: Option<Finite<f64>>) {
        let v = value.map(|f| *f);
        if let Some(ms) = v {
            self.mutate_css_anim(|anim, now_s| {
                let target_s = ms / 1000.0;
                anim.started_at = now_s - target_s + anim.delay;
                if let StyleAnimationState::Paused(ref mut p) = anim.state
                    && anim.duration > 0.0
                {
                    *p = ((target_s - anim.delay) / anim.duration).rem_euclid(1.0);
                }
            });
            self.mutate_css_transition(|trans, now_s| {
                let target_s = ms / 1000.0;
                trans.start_time = now_s - target_s + trans.delay;
                let dur = trans.property_animation.duration;
                if let StyleAnimationState::Paused(ref mut p) = trans.state
                    && dur > 0.0
                {
                    *p = ((target_s - trans.delay) / dur).clamp(0.0, 1.0);
                }
            });
        }
        self.current_time.set(v);
    }

    fn PlaybackRate(&self) -> Finite<f64> {
        Finite::new(self.playback_rate.get()).unwrap_or_else(|| Finite::wrap(1.0))
    }

    fn SetPlaybackRate(&self, rate: Finite<f64>) {
        self.playback_rate.set(*rate);
    }

    fn PlayState(&self) -> AnimationPlayState {
        if let Some(ps) = self.with_css_anim(|_, anim, _| match anim.state {
            StyleAnimationState::Canceled => AnimationPlayState::Idle,
            StyleAnimationState::Pending | StyleAnimationState::Running => {
                AnimationPlayState::Running
            },
            StyleAnimationState::Paused(_) => AnimationPlayState::Paused,
            StyleAnimationState::Finished => AnimationPlayState::Finished,
        }) {
            return ps;
        }
        if let Some(ps) = self.with_css_transition(|_, trans, _| match trans.state {
            StyleAnimationState::Canceled => AnimationPlayState::Idle,
            StyleAnimationState::Pending | StyleAnimationState::Running => {
                AnimationPlayState::Running
            },
            StyleAnimationState::Paused(_) => AnimationPlayState::Paused,
            StyleAnimationState::Finished => AnimationPlayState::Finished,
        }) {
            return ps;
        }
        self.play_state.get()
    }

    fn Pending(&self) -> bool {
        false
    }

    fn Ready(&self, cx: &mut JSContext) -> RootedPromise {
        let p = Promise::new(cx, &self.global());
        p.resolve_native(cx, &DomRoot::from_ref(self));
        p
    }

    fn Finished(&self, cx: &mut JSContext) -> RootedPromise {
        let p = Promise::new(cx, &self.global());
        p.resolve_native(cx, &DomRoot::from_ref(self));
        p
    }

    fn Cancel(&self) {
        self.mutate_css_anim(|anim, _| {
            anim.state = StyleAnimationState::Canceled;
        });
        self.mutate_css_transition(|trans, _| {
            trans.state = StyleAnimationState::Canceled;
        });
        self.play_state.set(AnimationPlayState::Idle);
        self.start_time.set(None);
        self.current_time.set(None);
    }

    fn Finish(&self) {
        self.mutate_css_anim(|anim, _| {
            anim.state = StyleAnimationState::Finished;
        });
        self.mutate_css_transition(|trans, _| {
            trans.state = StyleAnimationState::Finished;
        });
        self.play_state.set(AnimationPlayState::Finished);
    }

    fn Play(&self) {
        self.mutate_css_anim(|anim, now_s| {
            if let StyleAnimationState::Paused(progress) = anim.state {
                anim.started_at = now_s - progress * anim.duration;
            }
            anim.state = StyleAnimationState::Running;
        });
        self.mutate_css_transition(|trans, now_s| {
            if let StyleAnimationState::Paused(progress) = trans.state {
                trans.start_time = now_s - progress * trans.property_animation.duration;
            }
            trans.state = StyleAnimationState::Running;
        });
        self.play_state.set(AnimationPlayState::Running);
    }

    fn Pause(&self) {
        self.mutate_css_anim(|anim, now_s| {
            if matches!(
                anim.state,
                StyleAnimationState::Running | StyleAnimationState::Pending
            ) {
                let prog = if anim.duration > 0.0 {
                    ((now_s - anim.started_at) / anim.duration).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                anim.state = StyleAnimationState::Paused(prog);
            }
        });
        self.mutate_css_transition(|trans, now_s| {
            if matches!(
                trans.state,
                StyleAnimationState::Running | StyleAnimationState::Pending
            ) {
                let dur = trans.property_animation.duration;
                let prog = if dur > 0.0 {
                    ((now_s - trans.start_time) / dur).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                trans.state = StyleAnimationState::Paused(prog);
            }
        });
        self.play_state.set(AnimationPlayState::Paused);
    }

    fn UpdatePlaybackRate(&self, rate: Finite<f64>) {
        self.playback_rate.set(*rate);
    }

    fn Reverse(&self) {
        self.playback_rate.set(-self.playback_rate.get());
    }

    fn Persist(&self) {}

    fn CommitStyles(&self) {}
}
