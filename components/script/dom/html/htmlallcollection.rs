/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::HTMLAllCollectionBinding::HTMLAllCollectionMethods;
use crate::dom::bindings::codegen::Bindings::HTMLCollectionBinding::HTMLCollectionMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::html::htmlcollection::HTMLCollection;
use crate::dom::node::Node;
use crate::dom::window::Window;

/// <https://html.spec.whatwg.org/multipage/common-dom-interfaces.html#htmlallcollection>
/// Backed by SpiderMonkey `JSCLASS_EMULATES_UNDEFINED` (`[[IsHTMLDDA]]`) so `typeof document.all`
/// is `"undefined"` and `document.all == undefined` is `true`, while `document.all === undefined`
/// is strictly `false` (required by Google Polymer Resin and legacy web detection).
#[dom_struct]
pub(crate) struct HTMLAllCollection {
    reflector_: Reflector,
    collection: Dom<HTMLCollection>,
}

impl HTMLAllCollection {
    fn new_inherited(collection: &HTMLCollection) -> Self {
        Self {
            reflector_: Reflector::new(),
            collection: Dom::from_ref(collection),
        }
    }

    #[cfg_attr(crown, allow(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        root: &Node,
    ) -> DomRoot<HTMLAllCollection> {
        let collection = HTMLCollection::new_with_filter_fn(cx, window, root, |_, _| true);
        reflect_dom_object(
            cx,
            Box::new(Self::new_inherited(&collection)),
            window,
        )
    }
}

impl HTMLAllCollectionMethods<crate::DomTypeHolder> for HTMLAllCollection {
    fn Length(&self, cx: &JSContext) -> u32 {
        self.collection.Length(cx)
    }

    fn Item(&self, cx: &JSContext, index: Option<u32>) -> Option<DomRoot<Element>> {
        self.collection.Item(cx, index.unwrap_or(0))
    }

    fn NamedItem(&self, cx: &JSContext, name: DOMString) -> Option<DomRoot<Element>> {
        self.collection.NamedItem(cx, name)
    }
}
