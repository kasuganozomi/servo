/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_media::{ServoMedia, SupportsMediaType};
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::MediaSourceBinding::{
    EndOfStreamError, MediaSourceMethods, ReadyState,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::htmlmediaelement::HTMLMediaElement;
use crate::dom::media::sourcebuffer::{
    SourceBuffer, encode_vmse_add_track, encode_vmse_eos, encode_vmse_init,
    encode_vmse_remove_track, encode_vmse_set_duration,
};
use crate::dom::media::sourcebufferlist::SourceBufferList;
use crate::dom::timeranges::TimeRangesContainer;
use crate::dom::window::Window;

/// Checks W3C MSE MIME & codec support for the native media backend (`fMP4` + `WebM`).
pub(crate) fn is_mse_mime_supported(media_type: &str) -> bool {
    let trimmed = media_type.trim();
    if trimmed.is_empty() {
        return false;
    }
    let base = trimmed
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let is_mse_container = matches!(
        base.as_str(),
        "video/mp4" | "audio/mp4" | "video/webm" | "audio/webm"
    );
    if !is_mse_container {
        return false;
    }
    // Per W3C MSE Byte Stream Format Registry, MP4/WebM require explicit supported codecs.
    ServoMedia::get().can_play_type(trimmed) == SupportsMediaType::Probably
}

/// <https://w3c.github.io/media-source/#mediasource>
#[dom_struct]
pub(crate) struct MediaSource {
    eventtarget: EventTarget,
    source_buffers: Dom<SourceBufferList>,
    active_source_buffers: Dom<SourceBufferList>,
    ready_state: Cell<ReadyState>,
    duration: Cell<f64>,
    live_seekable_range: Cell<Option<(f64, f64)>>,
    media_element: MutNullableDom<HTMLMediaElement>,
    next_track_id: Cell<u32>,
}

impl MediaSource {
    fn new_inherited(
        source_buffers: &SourceBufferList,
        active_source_buffers: &SourceBufferList,
    ) -> Self {
        Self {
            eventtarget: EventTarget::new_inherited(),
            source_buffers: Dom::from_ref(source_buffers),
            active_source_buffers: Dom::from_ref(active_source_buffers),
            ready_state: Cell::new(ReadyState::Closed),
            duration: Cell::new(f64::NAN),
            live_seekable_range: Cell::new(None),
            media_element: Default::default(),
            next_track_id: Cell::new(1),
        }
    }

    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        let sb_list = SourceBufferList::new(cx, window);
        let active_list = SourceBufferList::new(cx, window);
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self::new_inherited(&sb_list, &active_list)),
            window,
            proto,
        )
    }

    pub(crate) fn ready_state_value(&self) -> ReadyState {
        self.ready_state.get()
    }

    pub(crate) fn duration_value(&self) -> f64 {
        self.duration.get()
    }

    pub(crate) fn media_element(&self) -> Option<DomRoot<HTMLMediaElement>> {
        self.media_element.get()
    }

    pub(crate) fn push_mse_packet(&self, pkt: Vec<u8>) {
        if let Some(media) = self.media_element.get() {
            media.push_mse_packet(pkt);
        }
    }

    /// Attaches this `MediaSource` to an `HTMLMediaElement` per W3C MSE §2.4.1.
    pub(crate) fn attach_to_media_element(&self, media: &HTMLMediaElement) -> bool {
        if self.ready_state.get() != ReadyState::Closed || self.media_element.get().is_some() {
            return false;
        }
        self.media_element.set(Some(media));
        self.ready_state.set(ReadyState::Open);
        media.push_mse_packet(encode_vmse_init());
        self.queue_event("sourceopen");
        true
    }

    /// Detaches from the associated `HTMLMediaElement` per W3C MSE §2.4.2.
    pub(crate) fn detach(&self) {
        if self.ready_state.get() == ReadyState::Closed && self.media_element.get().is_none() {
            return;
        }
        self.ready_state.set(ReadyState::Closed);
        self.duration.set(f64::NAN);
        self.live_seekable_range.set(None);
        for sb in self.source_buffers.snapshot() {
            sb.detach();
        }
        self.active_source_buffers.clear();
        self.source_buffers.clear();
        self.media_element.set(None);
        self.queue_event("sourceclose");
    }

    pub(crate) fn reopen_from_ended(&self) {
        if self.ready_state.get() == ReadyState::Ended {
            self.ready_state.set(ReadyState::Open);
            self.queue_event("sourceopen");
        }
    }

    pub(crate) fn maybe_set_init_duration(&self, dur: f64) {
        if self.duration.get().is_nan() && dur.is_finite() && dur > 0.0 {
            self.apply_duration(dur);
        }
    }

    pub(crate) fn maybe_extend_duration(&self, end_s: f64) {
        let cur = self.duration.get();
        if cur.is_nan() || (cur.is_finite() && end_s > cur) {
            self.apply_duration(end_s);
        }
    }

    fn apply_duration(&self, dur: f64) {
        self.duration.set(dur);
        let dur_us = if dur.is_finite() && dur >= 0.0 {
            (dur * 1_000_000.0).round() as i64
        } else {
            -1
        };
        self.push_mse_packet(encode_vmse_set_duration(dur_us));
        if let Some(media) = self.media_element.get() {
            media.update_mse_duration(dur);
        }
    }

    /// Computes W3C MSE §10.1 `HTMLMediaElement.buffered` intersection across active SourceBuffers.
    pub(crate) fn buffered_ranges(&self) -> TimeRangesContainer {
        let active = self.active_source_buffers.snapshot();
        if active.is_empty() {
            return TimeRangesContainer::default();
        }
        let mut per_sb: Vec<TimeRangesContainer> = active
            .iter()
            .map(|sb| sb.buffered_snapshot())
            .collect();

        if per_sb.iter().any(|r| r.is_empty()) {
            // If only one buffer has data so far (e.g., video arrived before audio), return empty
            // per W3C MSE intersection rule only when all active buffers are populated; wait:
            // during initial buffering, return empty until both tracks append.
            return TimeRangesContainer::default();
        }

        let ended = self.ready_state.get() == ReadyState::Ended;
        if ended {
            let max_end = per_sb
                .iter()
                .filter_map(|r| r.max_end())
                .fold(0.0f64, f64::max);
            for r in &mut per_sb {
                r.extend_last_end(max_end);
            }
        }

        let mut acc = per_sb.remove(0);
        for other in &per_sb {
            acc = acc.intersect(other);
        }
        acc
    }

    /// Computes W3C MSE §10.2 `HTMLMediaElement.seekable`.
    pub(crate) fn seekable_ranges(&self) -> TimeRangesContainer {
        let mut out = TimeRangesContainer::default();
        let dur = self.duration.get();
        if dur.is_finite() && dur > 0.0 {
            let _ = out.add(0.0, dur);
            return out;
        }
        if dur.is_infinite() && dur.is_sign_positive() {
            if let Some((start, end)) = self.live_seekable_range.get() {
                let _ = out.add(start, end);
                return out;
            }
            let buf = self.buffered_ranges();
            if let (Some(lo), Some(hi)) = (buf.min_start(), buf.max_end()) {
                let _ = out.add(lo, hi);
            }
        }
        out
    }

    fn any_buffer_updating(&self) -> bool {
        self.source_buffers
            .snapshot()
            .iter()
            .any(|sb| sb.is_updating())
    }

    fn queue_event(&self, name: &'static str) {
        let this = Trusted::new(self);
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue(task!(media_source_event: move |cx| {
                let this = this.root();
                this.upcast::<EventTarget>()
                    .fire_event(cx, Atom::from(name));
            }));
    }
}

impl MediaSourceMethods<crate::DomTypeHolder> for MediaSource {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> DomRoot<MediaSource> {
        MediaSource::new_with_proto(cx, window, proto)
    }

    fn SourceBuffers(&self) -> DomRoot<SourceBufferList> {
        DomRoot::from_ref(&*self.source_buffers)
    }

    fn ActiveSourceBuffers(&self) -> DomRoot<SourceBufferList> {
        DomRoot::from_ref(&*self.active_source_buffers)
    }

    fn ReadyState(&self) -> ReadyState {
        self.ready_state.get()
    }

    fn Duration(&self) -> f64 {
        if self.ready_state.get() == ReadyState::Closed {
            f64::NAN
        } else {
            self.duration.get()
        }
    }

    fn SetDuration(&self, value: f64) -> ErrorResult {
        if value < 0.0 || value.is_nan() {
            return Err(Error::Type(c"MediaSource duration must be non-negative".to_owned()));
        }
        if self.ready_state.get() != ReadyState::Open {
            return Err(Error::InvalidState(None));
        }
        if self.any_buffer_updating() {
            return Err(Error::InvalidState(None));
        }
        self.apply_duration(value);
        Ok(())
    }

    fn CanConstructInDedicatedWorker(_window: &Window) -> bool {
        false
    }

    fn AddSourceBuffer(&self, cx: &mut JSContext, type_: DOMString) -> Fallible<DomRoot<SourceBuffer>> {
        let mime = type_.str();
        if mime.is_empty() {
            return Err(Error::Type(c"MIME type must not be empty".to_owned()));
        }
        if !is_mse_mime_supported(&mime) {
            return Err(Error::NotSupported(Some(
                "Unsupported MSE MIME type".into(),
            )));
        }
        if self.ready_state.get() != ReadyState::Open {
            return Err(Error::InvalidState(None));
        }
        let track_id = self.next_track_id.get();
        self.next_track_id.set(track_id.saturating_add(1));

        let mime_owned = mime.to_string();
        let sb = SourceBuffer::new(
            cx,
            self.global().as_window(),
            self,
            track_id,
            mime_owned.clone(),
        );
        self.source_buffers.add(&sb);
        self.active_source_buffers.add(&sb);
        self.push_mse_packet(encode_vmse_add_track(track_id, &mime_owned));
        Ok(sb)
    }

    fn RemoveSourceBuffer(&self, source_buffer: &SourceBuffer) -> ErrorResult {
        if !self.source_buffers.contains(source_buffer) {
            return Err(Error::NotFound(None));
        }
        let tid = source_buffer.track_id();
        source_buffer.detach();
        self.active_source_buffers.remove(source_buffer);
        self.source_buffers.remove(source_buffer);
        self.push_mse_packet(encode_vmse_remove_track(tid));
        Ok(())
    }

    fn EndOfStream(&self, error: Option<EndOfStreamError>) -> ErrorResult {
        if self.ready_state.get() != ReadyState::Open {
            return Err(Error::InvalidState(None));
        }
        if self.any_buffer_updating() {
            return Err(Error::InvalidState(None));
        }
        self.ready_state.set(ReadyState::Ended);
        let code = match error {
            None => 0u8,
            Some(EndOfStreamError::Network) => 1u8,
            Some(EndOfStreamError::Decode) => 2u8,
        };
        if error.is_none() {
            // Update duration to highest buffered end time if currently unknown/infinite
            let max_end = self
                .source_buffers
                .snapshot()
                .iter()
                .filter_map(|sb| sb.buffered_snapshot().max_end())
                .fold(0.0f64, f64::max);
            if max_end > 0.0 && !self.duration.get().is_finite() {
                self.apply_duration(max_end);
            }
        }
        self.push_mse_packet(encode_vmse_eos(code));
        self.queue_event("sourceended");
        Ok(())
    }

    fn SetLiveSeekableRange(&self, start: Finite<f64>, end: Finite<f64>) -> ErrorResult {
        if self.ready_state.get() != ReadyState::Open {
            return Err(Error::InvalidState(None));
        }
        let s = *start;
        let e = *end;
        if s < 0.0 || s > e {
            return Err(Error::Type(c"Invalid live seekable range".to_owned()));
        }
        self.live_seekable_range.set(Some((s, e)));
        Ok(())
    }

    fn ClearLiveSeekableRange(&self) -> ErrorResult {
        if self.ready_state.get() != ReadyState::Open {
            return Err(Error::InvalidState(None));
        }
        self.live_seekable_range.set(None);
        Ok(())
    }

    fn IsTypeSupported(_window: &Window, type_: DOMString) -> bool {
        is_mse_mime_supported(&type_.str())
    }

    event_handler!(sourceopen, GetOnsourceopen, SetOnsourceopen);
    event_handler!(sourceended, GetOnsourceended, SetOnsourceended);
    event_handler!(sourceclose, GetOnsourceclose, SetOnsourceclose);
}
