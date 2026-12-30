/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::SourceBufferListBinding::SourceBufferListMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::eventtarget::EventTarget;
use crate::dom::media::sourcebuffer::SourceBuffer;
use crate::dom::window::Window;

/// <https://w3c.github.io/media-source/#sourcebufferlist>
#[dom_struct]
pub(crate) struct SourceBufferList {
    eventtarget: EventTarget,
    buffers: DomRefCell<Vec<Dom<SourceBuffer>>>,
}

impl SourceBufferList {
    fn new_inherited() -> Self {
        Self {
            eventtarget: EventTarget::new_inherited(),
            buffers: DomRefCell::new(Vec::new()),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<Self> {
        reflect_dom_object(cx, Box::new(Self::new_inherited()), window)
    }

    pub(crate) fn len(&self) -> usize {
        self.buffers.borrow().len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.buffers.borrow().is_empty()
    }

    pub(crate) fn contains(&self, sb: &SourceBuffer) -> bool {
        self.buffers.borrow().iter().any(|b| &**b == sb)
    }

    pub(crate) fn item(&self, idx: usize) -> Option<DomRoot<SourceBuffer>> {
        self.buffers
            .borrow()
            .get(idx)
            .map(|b| DomRoot::from_ref(&**b))
    }

    pub(crate) fn snapshot(&self) -> Vec<DomRoot<SourceBuffer>> {
        self.buffers
            .borrow()
            .iter()
            .map(|b| DomRoot::from_ref(&**b))
            .collect()
    }

    pub(crate) fn add(&self, sb: &SourceBuffer) {
        if self.contains(sb) {
            return;
        }
        self.buffers.borrow_mut().push(Dom::from_ref(sb));
        self.queue_event("addsourcebuffer");
    }

    pub(crate) fn remove(&self, sb: &SourceBuffer) -> bool {
        let mut list = self.buffers.borrow_mut();
        let before = list.len();
        list.retain(|b| &**b != sb);
        let removed = list.len() != before;
        drop(list);
        if removed {
            self.queue_event("removesourcebuffer");
        }
        removed
    }

    pub(crate) fn clear(&self) {
        let had = !self.buffers.borrow().is_empty();
        self.buffers.borrow_mut().clear();
        if had {
            self.queue_event("removesourcebuffer");
        }
    }

    fn queue_event(&self, name: &'static str) {
        let this = Trusted::new(self);
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue(task!(source_buffer_list_event: move |cx| {
                let this = this.root();
                this.upcast::<EventTarget>()
                    .fire_event(cx, Atom::from(name));
            }));
    }
}

impl SourceBufferListMethods<crate::DomTypeHolder> for SourceBufferList {
    fn Length(&self) -> u32 {
        self.len() as u32
    }

    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<SourceBuffer>> {
        self.item(index as usize)
    }

    event_handler!(
        addsourcebuffer,
        GetOnaddsourcebuffer,
        SetOnaddsourcebuffer
    );
    event_handler!(
        removesourcebuffer,
        GetOnremovesourcebuffer,
        SetOnremovesourcebuffer
    );
}
