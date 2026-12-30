/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use stylo_atoms::Atom;

use crate::dom::audio::audiotracklist::AudioTrackList;
use crate::dom::bindings::buffer_source::get_buffer_source_slice;
use crate::dom::bindings::codegen::Bindings::MediaSourceBinding::ReadyState as MseReadyState;
use crate::dom::bindings::codegen::Bindings::SourceBufferBinding::{
    AppendMode, SourceBufferMethods,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferViewOrArrayBuffer;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::media::mediasource::{MediaSource, is_mse_mime_supported};
use crate::dom::texttracklist::TextTrackList;
use crate::dom::timeranges::{TimeRanges, TimeRangesContainer};
use crate::dom::videotracklist::VideoTrackList;
use crate::dom::window::Window;

/// Zero-copy in-band binary protocol magic shared with the embedder MSE media backend (`VMSE v1`).
pub(crate) const VMSE_MAGIC: &[u8; 6] = b"VMSE\x00\x01";
pub(crate) const VMSE_OP_INIT_SESSION: u8 = 1;
pub(crate) const VMSE_OP_ADD_TRACK: u8 = 2;
pub(crate) const VMSE_OP_REMOVE_TRACK: u8 = 3;
pub(crate) const VMSE_OP_APPEND_BUFFER: u8 = 4;
pub(crate) const VMSE_OP_REMOVE_RANGE: u8 = 5;
pub(crate) const VMSE_OP_ABORT: u8 = 6;
pub(crate) const VMSE_OP_SET_DURATION: u8 = 7;
pub(crate) const VMSE_OP_END_OF_STREAM: u8 = 8;
pub(crate) const VMSE_OP_CHANGE_TYPE: u8 = 9;

pub(crate) fn encode_vmse_init() -> Vec<u8> {
    let mut out = Vec::with_capacity(7);
    out.extend_from_slice(VMSE_MAGIC);
    out.push(VMSE_OP_INIT_SESSION);
    out
}

pub(crate) fn encode_vmse_add_track(track_id: u32, mime: &str) -> Vec<u8> {
    let mb = mime.as_bytes();
    let mlen = mb.len().min(u16::MAX as usize);
    let mut out = Vec::with_capacity(13 + mlen);
    out.extend_from_slice(VMSE_MAGIC);
    out.push(VMSE_OP_ADD_TRACK);
    out.extend_from_slice(&track_id.to_le_bytes());
    out.extend_from_slice(&(mlen as u16).to_le_bytes());
    out.extend_from_slice(&mb[..mlen]);
    out
}

pub(crate) fn encode_vmse_remove_track(track_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(11);
    out.extend_from_slice(VMSE_MAGIC);
    out.push(VMSE_OP_REMOVE_TRACK);
    out.extend_from_slice(&track_id.to_le_bytes());
    out
}

pub(crate) fn encode_vmse_append_buffer(
    track_id: u32,
    timestamp_offset_us: i64,
    window_start_us: i64,
    window_end_us: i64,
    sequence_mode: bool,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(40 + data.len());
    out.extend_from_slice(VMSE_MAGIC);
    out.push(VMSE_OP_APPEND_BUFFER);
    out.extend_from_slice(&track_id.to_le_bytes());
    out.extend_from_slice(&timestamp_offset_us.to_le_bytes());
    out.extend_from_slice(&window_start_us.to_le_bytes());
    out.extend_from_slice(&window_end_us.to_le_bytes());
    out.push(u8::from(sequence_mode));
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out
}

pub(crate) fn encode_vmse_remove_range(track_id: u32, start_us: i64, end_us: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(27);
    out.extend_from_slice(VMSE_MAGIC);
    out.push(VMSE_OP_REMOVE_RANGE);
    out.extend_from_slice(&track_id.to_le_bytes());
    out.extend_from_slice(&start_us.to_le_bytes());
    out.extend_from_slice(&end_us.to_le_bytes());
    out
}

pub(crate) fn encode_vmse_abort(track_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(11);
    out.extend_from_slice(VMSE_MAGIC);
    out.push(VMSE_OP_ABORT);
    out.extend_from_slice(&track_id.to_le_bytes());
    out
}

pub(crate) fn encode_vmse_set_duration(duration_us: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(15);
    out.extend_from_slice(VMSE_MAGIC);
    out.push(VMSE_OP_SET_DURATION);
    out.extend_from_slice(&duration_us.to_le_bytes());
    out
}

pub(crate) fn encode_vmse_eos(error_code: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    out.extend_from_slice(VMSE_MAGIC);
    out.push(VMSE_OP_END_OF_STREAM);
    out.push(error_code);
    out
}

pub(crate) fn encode_vmse_change_type(track_id: u32, mime: &str) -> Vec<u8> {
    let mb = mime.as_bytes();
    let mlen = mb.len().min(u16::MAX as usize);
    let mut out = Vec::with_capacity(13 + mlen);
    out.extend_from_slice(VMSE_MAGIC);
    out.push(VMSE_OP_CHANGE_TYPE);
    out.extend_from_slice(&track_id.to_le_bytes());
    out.extend_from_slice(&(mlen as u16).to_le_bytes());
    out.extend_from_slice(&mb[..mlen]);
    out
}

#[inline]
fn secs_to_us_clamped(s: f64) -> i64 {
    if !s.is_finite() {
        if s.is_sign_positive() {
            i64::MAX
        } else {
            i64::MIN
        }
    } else {
        (s * 1_000_000.0).clamp(i64::MIN as f64, i64::MAX as f64) as i64
    }
}

/// Lightweight streaming container timestamp-range scanner (ISOBMFF fMP4 + WebM EBML) so
/// `SourceBuffer.buffered` and `HTMLMediaElement.buffered` are instantaneously exact on
/// `updateend` without waiting for async decoder threads or buffering `mdat` payloads in script.
#[derive(MallocSizeOf)]
struct MseRangeTracker {
    is_webm: bool,
    pending: Vec<u8>,
    // fMP4 state
    skip_bytes: usize,
    mp4_tracks: Vec<(u32, u32, i64, u32)>, // (track_id, timescale, edit_media_time, trex_def_dur)
    // WebM EBML state
    webm_timecode_scale_ns: u64,
    webm_cluster_tc: u64,
    // Sequence mode group end timestamp
    group_end_s: f64,
    highest_end_s: f64,
}

impl MseRangeTracker {
    fn new(mime: &str) -> Self {
        let lower = mime.to_ascii_lowercase();
        let is_webm = lower.contains("webm") || lower.contains("matroska");
        Self {
            is_webm,
            pending: Vec::new(),
            skip_bytes: 0,
            mp4_tracks: Vec::new(),
            webm_timecode_scale_ns: 1_000_000,
            webm_cluster_tc: 0,
            group_end_s: 0.0,
            highest_end_s: 0.0,
        }
    }

    fn reset_parser(&mut self) {
        self.pending.clear();
        self.skip_bytes = 0;
    }

    fn set_mime(&mut self, mime: &str) {
        let lower = mime.to_ascii_lowercase();
        self.is_webm = lower.contains("webm") || lower.contains("matroska");
        self.reset_parser();
    }

    /// Parses newly appended bytes and returns normalized media presentation ranges `(start_s, end_s)`.
    fn ingest(&mut self, chunk: &[u8]) -> (Vec<(f64, f64)>, Option<f64>) {
        if self.is_webm {
            self.ingest_webm(chunk)
        } else {
            self.ingest_mp4(chunk)
        }
    }

    fn ingest_mp4(&mut self, mut chunk: &[u8]) -> (Vec<(f64, f64)>, Option<f64>) {
        let mut ranges = Vec::new();
        let mut init_duration_s: Option<f64> = None;

        if self.skip_bytes > 0 {
            let take = self.skip_bytes.min(chunk.len());
            self.skip_bytes -= take;
            chunk = &chunk[take..];
        }
        if !chunk.is_empty() {
            self.pending.extend_from_slice(chunk);
        }

        let mut off = 0usize;
        while off + 8 <= self.pending.len() {
            let size32 = u32::from_be_bytes([
                self.pending[off],
                self.pending[off + 1],
                self.pending[off + 2],
                self.pending[off + 3],
            ]);
            let tag = [
                self.pending[off + 4],
                self.pending[off + 5],
                self.pending[off + 6],
                self.pending[off + 7],
            ];
            let (box_size, hdr_len) = if size32 == 1 {
                if off + 16 > self.pending.len() {
                    break;
                }
                let s64 = u64::from_be_bytes(self.pending[off + 8..off + 16].try_into().unwrap());
                (s64 as usize, 16usize)
            } else if size32 == 0 {
                // Unbounded box; wait for more or consume if mdat
                if &tag == b"mdat" {
                    off = self.pending.len();
                }
                break;
            } else {
                (size32 as usize, 8usize)
            };

            if box_size < hdr_len {
                // Corrupt box header; drop pending to resync on next append
                off = self.pending.len();
                break;
            }

            let is_metadata_box = matches!(&tag, b"moov" | b"moof");
            if !is_metadata_box {
                // Never buffer huge `mdat` or `sidx` payloads in script memory!
                let avail = self.pending.len() - off;
                if avail >= box_size {
                    off += box_size;
                    continue;
                } else {
                    self.skip_bytes = box_size - avail;
                    off = self.pending.len();
                    break;
                }
            }

            if off + box_size > self.pending.len() {
                break;
            }
            if &tag == b"moov" {
                let body = self.pending[off + hdr_len..off + box_size].to_vec();
                if let Some(dur) = self.parse_mp4_moov(&body) {
                    init_duration_s = Some(dur);
                }
            } else if &tag == b"moof" {
                let body = &self.pending[off + hdr_len..off + box_size];
                self.parse_mp4_moof(body, &mut ranges);
            }
            off += box_size;
        }

        if off > 0 {
            self.pending.drain(..off);
        }
        (ranges, init_duration_s)
    }

    fn parse_mp4_moov(&mut self, moov: &[u8]) -> Option<f64> {
        let mut mvhd_dur: Option<f64> = None;
        let mut trex_durs: Vec<(u32, u32)> = Vec::new();
        let mut parsed_tracks: Vec<(u32, u32, i64, u32)> = Vec::new();

        for (tag, body) in iter_mp4_boxes(moov) {
            match tag {
                b"mvhd" if body.len() >= 20 => {
                    let (ts, dur) = if body[0] == 1 && body.len() >= 32 {
                        (
                            u32::from_be_bytes(body[20..24].try_into().unwrap()),
                            u64::from_be_bytes(body[24..32].try_into().unwrap()),
                        )
                    } else {
                        (
                            u32::from_be_bytes(body[12..16].try_into().unwrap()),
                            u32::from_be_bytes(body[16..20].try_into().unwrap()) as u64,
                        )
                    };
                    if ts > 0 && dur > 0 && dur != u64::MAX && dur != u32::MAX as u64 {
                        mvhd_dur = Some(dur as f64 / ts as f64);
                    }
                },
                b"mvex" => {
                    for (mt, mb) in iter_mp4_boxes(body) {
                        if mt == b"trex" && mb.len() >= 16 {
                            let tid = u32::from_be_bytes(mb[4..8].try_into().unwrap());
                            let def_dur = u32::from_be_bytes(mb[12..16].try_into().unwrap());
                            trex_durs.push((tid, def_dur));
                        }
                    }
                },
                b"trak" => {
                    let mut tid = 0u32;
                    let mut timescale = 1000u32;
                    let mut edit_media_time = 0i64;
                    for (tt, tb) in iter_mp4_boxes(body) {
                        match tt {
                            b"tkhd" if tb.len() >= 24 => {
                                tid = if tb[0] == 1 {
                                    u32::from_be_bytes(tb[20..24].try_into().unwrap())
                                } else {
                                    u32::from_be_bytes(tb[12..16].try_into().unwrap())
                                };
                            },
                            b"edts" => {
                                for (et, eb) in iter_mp4_boxes(tb) {
                                    if et == b"elst" && eb.len() >= 8 {
                                        let ver = eb[0];
                                        let cnt = u32::from_be_bytes(eb[4..8].try_into().unwrap());
                                        let mut eoff = 8usize;
                                        for _ in 0..cnt {
                                            if ver == 1 && eoff + 20 <= eb.len() {
                                                let mt = i64::from_be_bytes(
                                                    eb[eoff + 8..eoff + 16].try_into().unwrap(),
                                                );
                                                if mt >= 0 {
                                                    edit_media_time = mt;
                                                    break;
                                                }
                                                eoff += 20;
                                            } else if ver == 0 && eoff + 12 <= eb.len() {
                                                let mt = i32::from_be_bytes(
                                                    eb[eoff + 4..eoff + 8].try_into().unwrap(),
                                                ) as i64;
                                                if mt >= 0 {
                                                    edit_media_time = mt;
                                                    break;
                                                }
                                                eoff += 12;
                                            } else {
                                                break;
                                            }
                                        }
                                    }
                                }
                            },
                            b"mdia" => {
                                for (mt, mb) in iter_mp4_boxes(tb) {
                                    if mt == b"mdhd" && mb.len() >= 20 {
                                        timescale = if mb[0] == 1 && mb.len() >= 24 {
                                            u32::from_be_bytes(mb[20..24].try_into().unwrap())
                                        } else {
                                            u32::from_be_bytes(mb[12..16].try_into().unwrap())
                                        }
                                        .max(1);
                                    }
                                }
                            },
                            _ => {},
                        }
                    }
                    if tid == 0 {
                        tid = (parsed_tracks.len() + 1) as u32;
                    }
                    parsed_tracks.push((tid, timescale, edit_media_time, 0));
                },
                _ => {},
            }
        }

        for tr in &mut parsed_tracks {
            if let Some(&(_, dd)) = trex_durs.iter().find(|&&(tid, _)| tid == tr.0) {
                tr.3 = dd;
            }
        }
        if !parsed_tracks.is_empty() {
            self.mp4_tracks = parsed_tracks;
        }
        mvhd_dur
    }

    fn parse_mp4_moof(&self, moof: &[u8], out: &mut Vec<(f64, f64)>) {
        for (tag, traf) in iter_mp4_boxes(moof) {
            if tag != b"traf" {
                continue;
            }
            let mut track_id = 0u32;
            let mut def_dur = 0u32;
            let mut base_decode_time = 0u64;
            let mut truns: Vec<&[u8]> = Vec::new();

            for (tt, tb) in iter_mp4_boxes(traf) {
                match tt {
                    b"tfhd" if tb.len() >= 8 => {
                        let flags =
                            ((tb[1] as u32) << 16) | ((tb[2] as u32) << 8) | (tb[3] as u32);
                        track_id = u32::from_be_bytes(tb[4..8].try_into().unwrap());
                        let mut off = 8usize;
                        if (flags & 0x000001) != 0 && off + 8 <= tb.len() {
                            off += 8;
                        }
                        if (flags & 0x000002) != 0 && off + 4 <= tb.len() {
                            off += 4;
                        }
                        if (flags & 0x000008) != 0 && off + 4 <= tb.len() {
                            def_dur = u32::from_be_bytes(tb[off..off + 4].try_into().unwrap());
                        }
                    },
                    b"tfdt" if tb.len() >= 8 => {
                        base_decode_time = if tb[0] == 1 && tb.len() >= 12 {
                            u64::from_be_bytes(tb[4..12].try_into().unwrap())
                        } else {
                            u32::from_be_bytes(tb[4..8].try_into().unwrap()) as u64
                        };
                    },
                    b"trun" if tb.len() >= 8 => truns.push(tb),
                    _ => {},
                }
            }

            let (_, timescale, edit_media_time, trex_dur) = self
                .mp4_tracks
                .iter()
                .find(|t| t.0 == track_id)
                .or_else(|| self.mp4_tracks.first())
                .copied()
                .unwrap_or((track_id, 90_000, 0, 0));
            if def_dur == 0 {
                def_dur = trex_dur;
            }

            let mut cur_dts = base_decode_time as i64;
            let mut min_pts: Option<i64> = None;
            let mut max_end: Option<i64> = None;

            for tb in truns {
                let ver = tb[0];
                let flags = ((tb[1] as u32) << 16) | ((tb[2] as u32) << 8) | (tb[3] as u32);
                let sample_count = u32::from_be_bytes(tb[4..8].try_into().unwrap()) as usize;
                let mut off = 8usize;
                if (flags & 0x000001) != 0 && off + 4 <= tb.len() {
                    off += 4;
                }
                if (flags & 0x000004) != 0 && off + 4 <= tb.len() {
                    off += 4;
                }
                for _ in 0..sample_count {
                    let dur = if (flags & 0x000100) != 0 {
                        if off + 4 > tb.len() {
                            break;
                        }
                        let v = u32::from_be_bytes(tb[off..off + 4].try_into().unwrap());
                        off += 4;
                        v
                    } else {
                        def_dur
                    };
                    if (flags & 0x000200) != 0 {
                        if off + 4 > tb.len() {
                            break;
                        }
                        off += 4;
                    }
                    if (flags & 0x000400) != 0 {
                        if off + 4 > tb.len() {
                            break;
                        }
                        off += 4;
                    }
                    let cto = if (flags & 0x000800) != 0 {
                        if off + 4 > tb.len() {
                            break;
                        }
                        let v = if ver == 1 {
                            i32::from_be_bytes(tb[off..off + 4].try_into().unwrap()) as i64
                        } else {
                            u32::from_be_bytes(tb[off..off + 4].try_into().unwrap()) as i64
                        };
                        off += 4;
                        v
                    } else {
                        0
                    };
                    let eff_dur = if dur > 0 { dur as i64 } else { (timescale / 30).max(1) as i64 };
                    let pts = (cur_dts + cto - edit_media_time).max(0);
                    let end = pts + eff_dur;
                    min_pts = Some(min_pts.map_or(pts, |m| m.min(pts)));
                    max_end = Some(max_end.map_or(end, |m| m.max(end)));
                    cur_dts += dur as i64;
                }
            }

            if let (Some(lo), Some(hi)) = (min_pts, max_end)
                && hi > lo
            {
                let ts = timescale.max(1) as f64;
                out.push((lo as f64 / ts, hi as f64 / ts));
            }
        }
    }

    fn ingest_webm(&mut self, chunk: &[u8]) -> (Vec<(f64, f64)>, Option<f64>) {
        self.pending.extend_from_slice(chunk);
        let mut ranges = Vec::new();
        let mut init_duration_s: Option<f64> = None;

        // Scan top-level and cluster-level EBML elements in `self.pending`.
        let mut off = 0usize;
        let mut min_s: Option<f64> = None;
        let mut max_s: Option<f64> = None;
        let mut last_step_s = 0.033f64;
        let mut prev_pts_s: Option<f64> = None;

        while off < self.pending.len() {
            let Some((id, id_len)) = read_ebml_id(&self.pending[off..]) else {
                break;
            };
            let Some((size_opt, sz_len)) = read_ebml_size(&self.pending[off + id_len..]) else {
                break;
            };
            let hdr_len = id_len + sz_len;
            // Master containers we descend into directly without waiting for full Segment end:
            // Segment (0x18538067), Info (0x1549A966), Cluster (0x1F43B675), BlockGroup (0xA0)
            if matches!(id, 0x18538067 | 0x1F43B675 | 0xA0) {
                off += hdr_len;
                continue;
            }
            let Some(size) = size_opt else {
                off += hdr_len;
                continue;
            };
            if off + hdr_len + size > self.pending.len() {
                break;
            }
            let payload = &self.pending[off + hdr_len..off + hdr_len + size];
            match id {
                0x1549A966 => {
                    // Info container: scan TimecodeScale (0x2AD7B1) & Duration (0x4489)
                    let mut ioff = 0usize;
                    let mut dur_ticks: Option<f64> = None;
                    while ioff < payload.len() {
                        let Some((cid, cl)) = read_ebml_id(&payload[ioff..]) else {
                            break;
                        };
                        let Some((Some(csz), csl)) = read_ebml_size(&payload[ioff + cl..]) else {
                            break;
                        };
                        if ioff + cl + csl + csz > payload.len() {
                            break;
                        }
                        let cpay = &payload[ioff + cl + csl..ioff + cl + csl + csz];
                        if cid == 0x2AD7B1 {
                            let scale = read_be_uint(cpay);
                            if scale > 0 {
                                self.webm_timecode_scale_ns = scale;
                            }
                        } else if cid == 0x4489 {
                            if cpay.len() == 4 {
                                dur_ticks =
                                    Some(f32::from_be_bytes(cpay.try_into().unwrap()) as f64);
                            } else if cpay.len() == 8 {
                                dur_ticks = Some(f64::from_be_bytes(cpay.try_into().unwrap()));
                            }
                        }
                        ioff += cl + csl + csz;
                    }
                    if let Some(dt) = dur_ticks {
                        let d_s = dt * (self.webm_timecode_scale_ns as f64) / 1e9;
                        if d_s.is_finite() && d_s > 0.0 {
                            init_duration_s = Some(d_s);
                        }
                    }
                },
                0xE7 => {
                    // Cluster Timecode
                    self.webm_cluster_tc = read_be_uint(payload);
                },
                0xA3 | 0xA1 => {
                    // SimpleBlock (0xA3) or Block (0xA1): track_vint + i16 rel_tc + flags
                    if let Some((_, tl)) = read_ebml_size(payload)
                        && tl + 3 <= payload.len()
                    {
                        let rel = i16::from_be_bytes([payload[tl], payload[tl + 1]]) as i64;
                        let abs_ticks = (self.webm_cluster_tc as i64 + rel).max(0) as f64;
                        let pts_s = abs_ticks * (self.webm_timecode_scale_ns as f64) / 1e9;
                        if let Some(prev) = prev_pts_s
                            && pts_s > prev
                            && (pts_s - prev) < 1.0
                        {
                            last_step_s = pts_s - prev;
                        }
                        prev_pts_s = Some(pts_s);
                        min_s = Some(min_s.map_or(pts_s, |m| m.min(pts_s)));
                        max_s = Some(max_s.map_or(pts_s, |m| m.max(pts_s)));
                    }
                },
                _ => {},
            }
            off += hdr_len + size;
        }

        if off > 0 {
            self.pending.drain(..off);
        }
        // Cap lingering partial bytes if a corrupt EBML stream stalls
        if self.pending.len() > 2 * 1024 * 1024 {
            self.pending.clear();
        }
        if let (Some(lo), Some(hi)) = (min_s, max_s) {
            ranges.push((lo, hi + last_step_s.max(0.01)));
        }
        (ranges, init_duration_s)
    }
}

fn iter_mp4_boxes(data: &[u8]) -> Vec<(&[u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 8 <= data.len() {
        let mut size =
            u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]) as u64;
        let tag: &[u8; 4] = data[off + 4..off + 8].try_into().unwrap();
        let mut hdr_len = 8usize;
        if size == 1 {
            if off + 16 > data.len() {
                break;
            }
            size = u64::from_be_bytes(data[off + 8..off + 16].try_into().unwrap());
            hdr_len = 16;
        } else if size == 0 {
            size = (data.len() - off) as u64;
        }
        let end = off.saturating_add(size as usize);
        if (size as usize) < hdr_len || end > data.len() {
            break;
        }
        out.push((tag, &data[off + hdr_len..end]));
        off = end;
    }
    out
}

fn read_ebml_id(b: &[u8]) -> Option<(u32, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || len > b.len() {
        return None;
    }
    let mut v = 0u32;
    for &byte in &b[..len] {
        v = (v << 8) | (byte as u32);
    }
    Some((v, len))
}

fn read_ebml_size(b: &[u8]) -> Option<(Option<usize>, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || len > b.len() {
        return None;
    }
    let mask = (1u8 << (8 - len)).wrapping_sub(1);
    let mut v = (first & mask) as u64;
    let mut all_ones = (first & mask) == mask;
    for &byte in &b[1..len] {
        v = (v << 8) | (byte as u64);
        if byte != 0xFF {
            all_ones = false;
        }
    }
    if all_ones {
        Some((None, len))
    } else {
        Some((Some(v as usize), len))
    }
}

fn read_be_uint(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &byte in b.iter().take(8) {
        v = (v << 8) | (byte as u64);
    }
    v
}

/// <https://w3c.github.io/media-source/#sourcebuffer>
#[dom_struct]
pub(crate) struct SourceBuffer {
    eventtarget: EventTarget,
    media_source: MutNullableDom<MediaSource>,
    track_id: u32,
    mime: DomRefCell<String>,
    mode: Cell<AppendMode>,
    updating: Cell<bool>,
    timestamp_offset: Cell<f64>,
    append_window_start: Cell<f64>,
    append_window_end: Cell<f64>,
    buffered: DomRefCell<TimeRangesContainer>,
    #[no_trace]
    tracker: DomRefCell<MseRangeTracker>,
    audio_tracks: MutNullableDom<AudioTrackList>,
    video_tracks: MutNullableDom<VideoTrackList>,
    text_tracks: MutNullableDom<TextTrackList>,
    generation: Cell<u32>,
}

impl SourceBuffer {
    fn new_inherited(media_source: &MediaSource, track_id: u32, mime: String) -> Self {
        let tracker = MseRangeTracker::new(&mime);
        Self {
            eventtarget: EventTarget::new_inherited(),
            media_source: MutNullableDom::new(Some(media_source)),
            track_id,
            mime: DomRefCell::new(mime),
            mode: Cell::new(AppendMode::Segments),
            updating: Cell::new(false),
            timestamp_offset: Cell::new(0.0),
            append_window_start: Cell::new(0.0),
            append_window_end: Cell::new(f64::INFINITY),
            buffered: DomRefCell::new(TimeRangesContainer::default()),
            tracker: DomRefCell::new(tracker),
            audio_tracks: Default::default(),
            video_tracks: Default::default(),
            text_tracks: Default::default(),
            generation: Cell::new(0),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        media_source: &MediaSource,
        track_id: u32,
        mime: String,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self::new_inherited(media_source, track_id, mime)),
            window,
        )
    }

    pub(crate) fn track_id(&self) -> u32 {
        self.track_id
    }

    pub(crate) fn is_updating(&self) -> bool {
        self.updating.get()
    }

    pub(crate) fn buffered_snapshot(&self) -> TimeRangesContainer {
        self.buffered.borrow().clone()
    }

    pub(crate) fn detach(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.updating.set(false);
        self.media_source.set(None);
    }

    fn require_attached(&self) -> Fallible<DomRoot<MediaSource>> {
        self.media_source
            .get()
            .ok_or_else(|| Error::InvalidState(None))
    }

    fn require_not_updating(&self) -> ErrorResult {
        if self.updating.get() {
            return Err(Error::InvalidState(None));
        }
        Ok(())
    }

    fn queue_update_lifecycle(&self) {
        let generation = self.generation.get();
        let this1 = Trusted::new(self);
        let this2 = Trusted::new(self);
        let global = self.global();
        let tm = global.task_manager();
        let task_source = tm.media_element_task_source();
        task_source.queue(task!(mse_sb_updatestart: move |cx| {
            let this = this1.root();
            if this.generation.get() != generation {
                return;
            }
            this.upcast::<EventTarget>()
                .fire_event(cx, Atom::from("updatestart"));
        }));
        task_source.queue(task!(mse_sb_updateend: move |cx| {
            let this = this2.root();
            if this.generation.get() != generation {
                return;
            }
            this.updating.set(false);
            this.upcast::<EventTarget>()
                .fire_event(cx, Atom::from("update"));
            this.upcast::<EventTarget>()
                .fire_event(cx, Atom::from("updateend"));
        }));
    }
}

impl SourceBufferMethods<crate::DomTypeHolder> for SourceBuffer {
    fn Mode(&self) -> AppendMode {
        self.mode.get()
    }

    fn SetMode(&self, value: AppendMode) -> ErrorResult {
        let ms = self.require_attached()?;
        self.require_not_updating()?;
        if ms.ready_state_value() == MseReadyState::Ended {
            ms.reopen_from_ended();
        }
        if value == AppendMode::Sequence {
            let mut tracker = self.tracker.borrow_mut();
            tracker.group_end_s = tracker.highest_end_s;
        }
        self.mode.set(value);
        Ok(())
    }

    fn Updating(&self) -> bool {
        self.updating.get()
    }

    fn GetBuffered(&self, cx: &mut JSContext) -> Fallible<DomRoot<TimeRanges>> {
        let _ = self.require_attached()?;
        let global = self.global();
        Ok(TimeRanges::new(
            cx,
            global.as_window(),
            self.buffered.borrow().clone(),
        ))
    }

    fn TimestampOffset(&self) -> Finite<f64> {
        Finite::wrap(self.timestamp_offset.get())
    }

    fn SetTimestampOffset(&self, value: Finite<f64>) -> ErrorResult {
        let ms = self.require_attached()?;
        self.require_not_updating()?;
        if ms.ready_state_value() == MseReadyState::Ended {
            ms.reopen_from_ended();
        }
        self.timestamp_offset.set(*value);
        if self.mode.get() == AppendMode::Sequence {
            self.tracker.borrow_mut().group_end_s = *value;
        }
        Ok(())
    }

    fn AudioTracks(&self, cx: &mut JSContext) -> DomRoot<AudioTrackList> {
        let global = self.global();
        let window = global.as_window();
        self.audio_tracks
            .or_init(|| AudioTrackList::new(cx, window, &[], None))
    }

    fn VideoTracks(&self, cx: &mut JSContext) -> DomRoot<VideoTrackList> {
        let global = self.global();
        let window = global.as_window();
        self.video_tracks
            .or_init(|| VideoTrackList::new(cx, window, &[], None))
    }

    fn TextTracks(&self, cx: &mut JSContext) -> DomRoot<TextTrackList> {
        let global = self.global();
        let window = global.as_window();
        if let Some(media) = self.media_source.get().and_then(|ms| ms.media_element()) {
            self.text_tracks
                .or_init(|| TextTrackList::new(cx, &media, window, &[]))
        } else {
            let doc = window.Document();
            let media = crate::dom::html::htmlvideoelement::HTMLVideoElement::new(
                cx,
                html5ever::local_name!("video"),
                None,
                &doc,
                None,
            );
            self.text_tracks.or_init(|| {
                TextTrackList::new(
                    cx,
                    media.upcast::<crate::dom::html::htmlmediaelement::HTMLMediaElement>(),
                    window,
                    &[],
                )
            })
        }
    }

    fn AppendWindowStart(&self) -> Finite<f64> {
        Finite::wrap(self.append_window_start.get())
    }

    fn SetAppendWindowStart(&self, value: Finite<f64>) -> ErrorResult {
        let _ = self.require_attached()?;
        self.require_not_updating()?;
        let v = *value;
        if v < 0.0 || v >= self.append_window_end.get() {
            return Err(Error::Type(c"Invalid appendWindowStart".to_owned()));
        }
        self.append_window_start.set(v);
        Ok(())
    }

    fn AppendWindowEnd(&self) -> f64 {
        self.append_window_end.get()
    }

    fn SetAppendWindowEnd(&self, value: f64) -> ErrorResult {
        let _ = self.require_attached()?;
        self.require_not_updating()?;
        if value.is_nan() || value <= self.append_window_start.get() {
            return Err(Error::Type(c"Invalid appendWindowEnd".to_owned()));
        }
        self.append_window_end.set(value);
        Ok(())
    }

    fn AppendBuffer(&self, cx: &mut JSContext, data: ArrayBufferViewOrArrayBuffer) -> ErrorResult {
        let ms = self.require_attached()?;
        self.require_not_updating()?;
        if ms.ready_state_value() == MseReadyState::Ended {
            ms.reopen_from_ended();
        }

        let bytes = get_buffer_source_slice(&data, cx.no_gc());
        let sequence_mode = self.mode.get() == AppendMode::Sequence;
        let win_start = self.append_window_start.get();
        let win_end = self.append_window_end.get();

        // Update script-side buffered ranges synchronously so `sb.buffered` is 100% accurate by `updateend`
        let (raw_ranges, init_dur_s) = self.tracker.borrow_mut().ingest(bytes);
        if let Some(dur) = init_dur_s {
            ms.maybe_set_init_duration(dur);
        }

        let mut ts_off = self.timestamp_offset.get();
        if sequence_mode && let Some(&(first_lo, _)) = raw_ranges.first() {
            let group_end = self.tracker.borrow().group_end_s;
            ts_off = group_end - first_lo;
            self.timestamp_offset.set(ts_off);
        }

        let mut max_appended_end = 0.0f64;
        if !raw_ranges.is_empty() {
            let mut buf = self.buffered.borrow_mut();
            for (lo, hi) in raw_ranges {
                let adj_lo = (lo + ts_off).max(win_start).max(0.0);
                let adj_hi = (hi + ts_off).min(win_end);
                if adj_hi > adj_lo {
                    // W3C MSE §3.5.12 Track Buffer Range adjacency tolerance (125 ms) so
                    // contiguous fMP4/WebM segments coalesce cleanly without micro-gaps.
                    let _ = buf.add_with_tolerance(adj_lo, adj_hi, 0.125);
                    if adj_hi > max_appended_end {
                        max_appended_end = adj_hi;
                    }
                }
            }
            if max_appended_end > 0.0 {
                let mut tr = self.tracker.borrow_mut();
                if max_appended_end > tr.highest_end_s {
                    tr.highest_end_s = max_appended_end;
                }
                if sequence_mode {
                    tr.group_end_s = max_appended_end;
                }
            }
        }
        if max_appended_end > 0.0 {
            ms.maybe_extend_duration(max_appended_end);
        }

        if !bytes.is_empty() {
            let pkt = encode_vmse_append_buffer(
                self.track_id,
                secs_to_us_clamped(ts_off),
                secs_to_us_clamped(win_start),
                secs_to_us_clamped(win_end),
                sequence_mode,
                bytes,
            );
            ms.push_mse_packet(pkt);
        }

        self.updating.set(true);
        self.queue_update_lifecycle();
        Ok(())
    }

    fn Abort(&self) -> ErrorResult {
        let ms = self.require_attached()?;
        if ms.ready_state_value() != MseReadyState::Open {
            return Err(Error::InvalidState(None));
        }
        self.tracker.borrow_mut().reset_parser();
        self.append_window_start.set(0.0);
        self.append_window_end.set(f64::INFINITY);
        ms.push_mse_packet(encode_vmse_abort(self.track_id));

        if self.updating.get() {
            self.generation.set(self.generation.get().wrapping_add(1));
            self.updating.set(false);
            let this = Trusted::new(self);
            self.global()
                .task_manager()
                .media_element_task_source()
                .queue(task!(mse_sb_abort: move |cx| {
                    let this = this.root();
                    this.upcast::<EventTarget>()
                        .fire_event(cx, Atom::from("abort"));
                    this.upcast::<EventTarget>()
                        .fire_event(cx, Atom::from("updateend"));
                }));
        }
        Ok(())
    }

    fn ChangeType(&self, type_: DOMString) -> ErrorResult {
        let ms = self.require_attached()?;
        let mime = type_.str();
        if mime.is_empty() {
            return Err(Error::Type(c"MIME type must not be empty".to_owned()));
        }
        self.require_not_updating()?;
        if !is_mse_mime_supported(&mime) {
            return Err(Error::NotSupported(Some(
                "Unsupported MSE MIME type".into(),
            )));
        }
        if ms.ready_state_value() == MseReadyState::Ended {
            ms.reopen_from_ended();
        }
        let mime_owned = mime.to_string();
        *self.mime.borrow_mut() = mime_owned.clone();
        self.tracker.borrow_mut().set_mime(&mime_owned);
        ms.push_mse_packet(encode_vmse_change_type(self.track_id, &mime_owned));
        Ok(())
    }

    fn Remove(&self, start: Finite<f64>, end: f64) -> ErrorResult {
        let ms = self.require_attached()?;
        self.require_not_updating()?;
        let s = *start;
        let dur = ms.duration_value();
        if s < 0.0 || (dur.is_finite() && s > dur) || end.is_nan() || end <= s {
            return Err(Error::Type(c"Invalid SourceBuffer.remove range".to_owned()));
        }
        if ms.ready_state_value() == MseReadyState::Ended {
            ms.reopen_from_ended();
        }
        self.buffered.borrow_mut().remove(s, end);
        ms.push_mse_packet(encode_vmse_remove_range(
            self.track_id,
            secs_to_us_clamped(s),
            secs_to_us_clamped(end),
        ));
        self.updating.set(true);
        self.queue_update_lifecycle();
        Ok(())
    }

    event_handler!(updatestart, GetOnupdatestart, SetOnupdatestart);
    event_handler!(update, GetOnupdate, SetOnupdate);
    event_handler!(updateend, GetOnupdateend, SetOnupdateend);
    event_handler!(error, GetOnerror, SetOnerror);
    event_handler!(abort, GetOnabort, SetOnabort);
}
