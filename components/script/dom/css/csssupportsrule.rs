/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::shared_lock::{SharedRwLockReadGuard, ToCssWithGuard};
use style::stylesheets::{ContainerRule, CssRuleType, SupportsRule};
use style_traits::ToCss;

use super::cssconditionrule::CSSConditionRule;
use super::cssrule::SpecificCSSRule;
use super::cssstylesheet::CSSStyleSheet;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::css::cssgroupingrule::CSSGroupingRule;
use crate::dom::window::Window;

enum ConditionalBackingRule {
    Supports(Arc<SupportsRule>),
    Container(Arc<ContainerRule>),
}

#[dom_struct]
pub(crate) struct CSSSupportsRule {
    css_condition_rule: CSSConditionRule,
    #[ignore_malloc_size_of = "Stylo"]
    #[no_trace]
    supports_rule: RefCell<ConditionalBackingRule>,
}

impl CSSSupportsRule {
    fn new_inherited(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        supportsrule: Arc<SupportsRule>,
    ) -> CSSSupportsRule {
        let list = supportsrule.rules.clone();
        CSSSupportsRule {
            css_condition_rule: CSSConditionRule::new_inherited(
                parent_rule,
                parent_stylesheet,
                list,
            ),
            supports_rule: RefCell::new(ConditionalBackingRule::Supports(supportsrule)),
        }
    }

    fn new_inherited_container(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        containerrule: Arc<ContainerRule>,
    ) -> CSSSupportsRule {
        let list = containerrule.rules.clone();
        CSSSupportsRule {
            css_condition_rule: CSSConditionRule::new_inherited(
                parent_rule,
                parent_stylesheet,
                list,
            ),
            supports_rule: RefCell::new(ConditionalBackingRule::Container(containerrule)),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        supportsrule: Arc<SupportsRule>,
    ) -> DomRoot<CSSSupportsRule> {
        reflect_dom_object(
            cx,
            Box::new(CSSSupportsRule::new_inherited(
                parent_rule,
                parent_stylesheet,
                supportsrule,
            )),
            window,
        )
    }

    pub(crate) fn new_container(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        containerrule: Arc<ContainerRule>,
    ) -> DomRoot<CSSSupportsRule> {
        reflect_dom_object(
            cx,
            Box::new(CSSSupportsRule::new_inherited_container(
                parent_rule,
                parent_stylesheet,
                containerrule,
            )),
            window,
        )
    }

    /// <https://drafts.csswg.org/css-conditional-3/#the-csssupportsrule-interface>
    pub(crate) fn get_condition_text(&self) -> DOMString {
        match &*self.supports_rule.borrow() {
            ConditionalBackingRule::Supports(r) => r.condition.to_css_string().into(),
            ConditionalBackingRule::Container(r) => r.conditions.to_css_string().into(),
        }
    }

    pub(crate) fn update_rule(
        &self,
        supportsrule: Arc<SupportsRule>,
        guard: &SharedRwLockReadGuard,
    ) {
        self.css_condition_rule
            .update_rules(supportsrule.rules.clone(), guard);
        *self.supports_rule.borrow_mut() = ConditionalBackingRule::Supports(supportsrule);
    }

    pub(crate) fn update_container_rule(
        &self,
        containerrule: Arc<ContainerRule>,
        guard: &SharedRwLockReadGuard,
    ) {
        self.css_condition_rule
            .update_rules(containerrule.rules.clone(), guard);
        *self.supports_rule.borrow_mut() = ConditionalBackingRule::Container(containerrule);
    }
}

impl SpecificCSSRule for CSSSupportsRule {
    fn ty(&self) -> CssRuleType {
        match &*self.supports_rule.borrow() {
            ConditionalBackingRule::Supports(_) => CssRuleType::Supports,
            ConditionalBackingRule::Container(_) => CssRuleType::Container,
        }
    }

    fn get_css(&self) -> DOMString {
        let guard = self.css_condition_rule.shared_lock().read();
        match &*self.supports_rule.borrow() {
            ConditionalBackingRule::Supports(r) => r.to_css_string(&guard).into(),
            ConditionalBackingRule::Container(r) => r.to_css_string(&guard).into(),
        }
    }
}
