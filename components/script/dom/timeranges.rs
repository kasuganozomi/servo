/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::fmt;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::TimeRangesBinding::TimeRangesMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::DomRoot;
use crate::dom::window::Window;

#[derive(Clone, JSTraceable, MallocSizeOf)]
struct TimeRange {
    start: f64,
    end: f64,
}

impl TimeRange {
    pub(crate) fn union(&mut self, other: &TimeRange) {
        self.start = f64::min(self.start, other.start);
        self.end = f64::max(self.end, other.end);
    }

    fn contains(&self, time: f64) -> bool {
        self.start <= time && time < self.end
    }

    fn is_overlapping(&self, other: &TimeRange) -> bool {
        // This also covers the case where `self` is entirely contained within `other`,
        // for example: `self` = [2,3) and `other` = [1,4).
        self.contains(other.start) || self.contains(other.end) || other.contains(self.start)
    }

    fn is_contiguous(&self, other: &TimeRange) -> bool {
        other.start == self.end || other.end == self.start
    }

    pub(crate) fn is_before(&self, other: &TimeRange) -> bool {
        other.start >= self.end
    }
}

impl fmt::Debug for TimeRange {
    fn fmt(&self, fmt: &mut fmt::Formatter) -> Result<(), fmt::Error> {
        write!(fmt, "[{},{})", self.start, self.end)
    }
}

#[derive(Debug)]
pub enum TimeRangesError {
    EndOlderThanStart,
    OutOfRange,
}

#[derive(Clone, Debug, Default, JSTraceable, MallocSizeOf)]
pub struct TimeRangesContainer {
    ranges: Vec<TimeRange>,
}

impl TimeRangesContainer {
    #[expect(clippy::len_without_is_empty)]
    pub fn len(&self) -> u32 {
        self.ranges.len() as u32
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn start(&self, index: u32) -> Result<f64, TimeRangesError> {
        self.ranges
            .get(index as usize)
            .map(|r| r.start)
            .ok_or(TimeRangesError::OutOfRange)
    }

    pub fn end(&self, index: u32) -> Result<f64, TimeRangesError> {
        self.ranges
            .get(index as usize)
            .map(|r| r.end)
            .ok_or(TimeRangesError::OutOfRange)
    }

    pub fn add(&mut self, start: f64, end: f64) -> Result<(), TimeRangesError> {
        self.add_with_tolerance(start, end, 0.0)
    }

    /// Inserts `[start, end)` and merges with any existing range overlapping or within
    /// `tolerance` seconds (required by W3C MSE §3.5.12 so adjacent fMP4/WebM segments with
    /// sub-frame timescale rounding never fragment `SourceBuffer.buffered` into micro-holes).
    pub fn add_with_tolerance(
        &mut self,
        start: f64,
        end: f64,
        tolerance: f64,
    ) -> Result<(), TimeRangesError> {
        if start > end {
            return Err(TimeRangesError::EndOlderThanStart);
        }

        let mut new_range = TimeRange { start, end };
        let tol = tolerance.max(0.0);

        let mut idx = 0;
        while idx < self.ranges.len() {
            let existing = &self.ranges[idx];
            let touches = if tol > 0.0 {
                new_range.start <= existing.end + tol && existing.start <= new_range.end + tol
            } else {
                new_range.is_overlapping(existing) || new_range.is_contiguous(existing)
            };
            if touches {
                new_range.union(existing);
                self.ranges.remove(idx);
            } else if new_range.is_before(existing) &&
                (idx == 0 || self.ranges[idx - 1].is_before(&new_range))
            {
                self.ranges.insert(idx, new_range);
                return Ok(());
            } else {
                idx += 1;
            }
        }

        // Insert at the end.
        self.ranges.insert(idx, new_range);

        Ok(())
    }

    /// Removes all intervals intersecting `[start, end)` (used by W3C MSE `SourceBuffer.remove`).
    pub fn remove(&mut self, start: f64, end: f64) {
        if start >= end {
            return;
        }
        let mut updated = Vec::with_capacity(self.ranges.len() + 1);
        for r in &self.ranges {
            if r.end <= start || r.start >= end {
                updated.push(r.clone());
            } else {
                if r.start < start {
                    updated.push(TimeRange {
                        start: r.start,
                        end: start,
                    });
                }
                if r.end > end {
                    updated.push(TimeRange {
                        start: end,
                        end: r.end,
                    });
                }
            }
        }
        self.ranges = updated;
    }

    /// Intersects two normalized `TimeRangesContainer` sets (used by W3C MSE `HTMLMediaElement.buffered`).
    pub fn intersect(&self, other: &TimeRangesContainer) -> TimeRangesContainer {
        let mut out = TimeRangesContainer::default();
        let mut i = 0usize;
        let mut j = 0usize;
        while i < self.ranges.len() && j < other.ranges.len() {
            let a = &self.ranges[i];
            let b = &other.ranges[j];
            let lo = a.start.max(b.start);
            let hi = a.end.min(b.end);
            if lo < hi {
                let _ = out.add_with_tolerance(lo, hi, 0.125);
            }
            if a.end < b.end {
                i += 1;
            } else {
                j += 1;
            }
        }
        out
    }

    pub fn max_end(&self) -> Option<f64> {
        self.ranges.last().map(|r| r.end)
    }

    pub fn min_start(&self) -> Option<f64> {
        self.ranges.first().map(|r| r.start)
    }

    /// Extends the final range's end to `new_end` if `new_end` is greater (W3C MSE ended-state buffered rule).
    pub fn extend_last_end(&mut self, new_end: f64) {
        if let Some(last) = self.ranges.last_mut()
            && new_end > last.end
        {
            last.end = new_end;
        }
    }
}

#[dom_struct]
pub(crate) struct TimeRanges {
    reflector_: Reflector,
    ranges: TimeRangesContainer,
}

impl TimeRanges {
    fn new_inherited(ranges: TimeRangesContainer) -> TimeRanges {
        Self {
            reflector_: Reflector::new(),
            ranges,
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        ranges: TimeRangesContainer,
    ) -> DomRoot<TimeRanges> {
        reflect_dom_object(cx, Box::new(TimeRanges::new_inherited(ranges)), window)
    }
}

impl TimeRangesMethods<crate::DomTypeHolder> for TimeRanges {
    /// <https://html.spec.whatwg.org/multipage/#dom-timeranges-length>
    fn Length(&self) -> u32 {
        self.ranges.len()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-timeranges-start>
    fn Start(&self, index: u32) -> Fallible<Finite<f64>> {
        self.ranges
            .start(index)
            .map(Finite::wrap)
            .map_err(|_| Error::IndexSize(None))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-timeranges-end>
    fn End(&self, index: u32) -> Fallible<Finite<f64>> {
        self.ranges
            .end(index)
            .map(Finite::wrap)
            .map_err(|_| Error::IndexSize(None))
    }
}
