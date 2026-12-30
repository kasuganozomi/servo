/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};

use atomic_refcell::AtomicRefCell;
use base64::Engine as _;
use bytes::{Bytes, BytesMut};
use cssparser::Parser;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use layout_api::{SVGElementData, TrustedNodeAddress};
use net_traits::request::{Destination, Initiator, RequestId};
use net_traits::{FetchMetadata, NetworkError, ResourceFetchTiming};
use rustc_hash::{FxHashMap, FxHashSet};
use script_bindings::codegen::GenericBindings::SVGSVGElementBinding::SVGSVGElementMethods;
use script_bindings::refcounted::Trusted;
use servo_url::ServoUrl;
use style::attr::{AttrValue, parse_double};
use style::parser::ParserContext;
use style::properties::{LonghandId, PropertyId};
use style::str::char_is_whitespace;
use style::stylesheets::Origin;
use style::values::specified::LengthPercentage;
use style_traits::ParsingMode;
use uuid::Uuid;
use xml5ever::serialize::TraversalScope;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::{
    DocumentMethods, DocumentReadyState,
};
use crate::dom::bindings::codegen::Bindings::DocumentFragmentBinding::DocumentFragmentMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::UnionTypes::StringOrElementCreationOptions;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, LayoutDom, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::console::Console;
use crate::dom::csp::{GlobalCspReporting, Violation};
use crate::dom::document::{Document, HasBrowsingContext, IsHTMLDocument};
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::globalscope::GlobalScope;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{
    ChildrenMutation, CloneChildrenFlag, Node, NodeDamage, NodeTraits, UnbindContext,
};
use crate::dom::servoparser::ServoParser;
use crate::dom::svg::svganimatedrect::SVGAnimatedRect;
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;
use crate::dom::window::Window;
use crate::event_loop::document_loader::DocumentLoader;
use crate::fetch::fetch::create_a_potential_cors_request_with_claim;
use crate::fetch::network_listener::FetchResponseListener;
use crate::url::ensure_blob_referenced_by_url_is_kept_alive;
use script_traits::DocumentActivity;

enum CachedSprite {
    Loading(Vec<Trusted<SVGSVGElement>>),
    Ready(String),
    Failed,
}

static EXTERNAL_SVG_SPRITES: LazyLock<Mutex<FxHashMap<String, CachedSprite>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

struct ExternalSvgSpriteFetch {
    cache_key: String,
    body: BytesMut,
}

impl FetchResponseListener for ExternalSvgSpriteFetch {
    fn process_request_body(&mut self, _: &GlobalScope, _: RequestId) {}

    fn process_response(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        _: Result<FetchMetadata, NetworkError>,
    ) {
    }

    fn process_response_chunk(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        chunk: Bytes,
    ) {
        if self.body.len() + chunk.len() <= 2 * 1024 * 1024 {
            self.body.extend_from_slice(&chunk);
        }
    }

    fn process_response_eof(
        self,
        cx: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        response_result: Result<(), NetworkError>,
        _: ResourceFetchTiming,
    ) {
        let waiters = {
            let mut cache = EXTERNAL_SVG_SPRITES.lock().unwrap();
            let prev = if response_result.is_ok() && !self.body.is_empty() {
                if cache.len() >= 64 {
                    cache.retain(|_, v| matches!(v, CachedSprite::Loading(_)));
                }
                cache.insert(
                    self.cache_key,
                    CachedSprite::Ready(String::from_utf8_lossy(&self.body).into_owned()),
                )
            } else {
                cache.insert(self.cache_key, CachedSprite::Failed)
            };
            match prev {
                Some(CachedSprite::Loading(w)) => w,
                _ => Vec::new(),
            }
        };
        for waiter in waiters {
            let svg = waiter.root();
            svg.invalidate_cached_serialized_subtree_and_rasterization_result(cx.no_gc());
        }
    }

    fn process_csp_violations(
        &mut self,
        cx: &mut JSContext,
        global: &GlobalScope,
        _: RequestId,
        violations: Vec<Violation>,
    ) {
        global.report_csp_violations(cx, violations, None, None);
    }

    fn process_content_length(&mut self, _: RequestId, size: usize) {
        if size <= 2 * 1024 * 1024 {
            self.body.reserve(size.saturating_sub(self.body.len()));
        }
    }
}

#[dom_struct]
pub(crate) struct SVGSVGElement {
    svggraphicselement: SVGGraphicsElement,
    #[no_trace]
    uuid: Uuid,
    viewbox_ratio: Cell<Option<f32>>,
    viewbox_rect: MutNullableDom<SVGAnimatedRect>,
    // The XML source of subtree rooted at this SVG element, serialized into
    // a base64 encoded `data:` url. This is cached to avoid recomputation
    // on each layout and must be invalidated when the subtree changes.
    #[no_trace]
    cached_serialized_data_url: AtomicRefCell<Option<Result<ServoUrl, ()>>>,
}

impl SVGSVGElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGSVGElement {
        SVGSVGElement {
            svggraphicselement: SVGGraphicsElement::new_inherited(local_name, prefix, document),
            uuid: Uuid::new_v4(),
            viewbox_ratio: Default::default(),
            viewbox_rect: Default::default(),
            cached_serialized_data_url: Default::default(),
        }
    }

    #[cfg_attr(crown, allow(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGSVGElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGSVGElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }

    pub(crate) fn serialize_and_cache_subtree(&self, cx: &mut js::context::JSContext) {
        let document_fragment = self.owner_document().CreateDocumentFragment(cx);
        let cloned_node = Node::clone(
            cx,
            self.upcast(),
            None,
            CloneChildrenFlag::CloneChildren,
            None,
        );
        if document_fragment
            .upcast::<Node>()
            .AppendChild(cx, &cloned_node)
            .is_err()
        {
            error!("Unable to clone SVG tree");
            *self.cached_serialized_data_url.borrow_mut() = Some(Err(()));
            return;
        }

        self.inline_computed_svg_styles(cx, self.upcast(), &cloned_node);
        self.process_use_elements(cx, &cloned_node);
        self.inline_cross_svg_url_refs(cx, &cloned_node);
        // `resvg`/`usvg` ignores `<foreignObject>` HTML children. Universally expand any
        // `<foreignObject>` carrying a CSS `conic-gradient(...)` (such as modern multi-stop
        // vector brand emblems) into native SVG `<g><path .../></g>` wedges preserving its
        // `transform`, `filter`, `clip-path`, and `opacity` on the detached clone!
        self.expand_foreign_object_conic_gradients(cx, &cloned_node);
        // `xml5ever::XmlSerializer` unconditionally emits `xmlns="http://www.w3.org/2000/svg"`
        // from each element's `QualName.ns`. Leaving an explicit DOM `xmlns` attribute on `<svg>`
        // (as YouTube/GitHub icons do) emits duplicate `xmlns="..." xmlns="..."`, which causes
        // `roxmltree`/`usvg` to reject the entire SVG with `DuplicatedAttribute`!
        self.strip_redundant_xmlns_attrs(cx, &cloned_node);

        let Ok(xml_source) = cloned_node.xml_serialize(TraversalScope::IncludeNode) else {
            *self.cached_serialized_data_url.borrow_mut() = Some(Err(()));
            return;
        };

        let xml_source: String = xml_source.into();
        let base64_encoded_source = base64::engine::general_purpose::STANDARD.encode(xml_source);
        let data_url = format!("data:image/svg+xml;base64,{base64_encoded_source}");
        match ServoUrl::parse(&data_url) {
            Ok(url) => *self.cached_serialized_data_url.borrow_mut() = Some(Ok(url)),
            Err(error) => error!("Unable to parse serialized SVG data url: {error}"),
        };
    }

    fn strip_redundant_xmlns_attrs(&self, cx: &mut JSContext, root_node: &Node) {
        for node in root_node.traverse_preorder(ShadowIncluding::No) {
            if let Some(el) = node.downcast::<Element>() {
                el.remove_attribute(cx, &ns!(xmlns), &local_name!("xmlns"));
                el.remove_attribute(cx, &ns!(), &local_name!("xmlns"));
            }
        }
    }

    /// Converts CSS Color 4 paints (`rgba(...)`, space-separated `rgb(r g b / a)`, `#RRGGBBAA`,
    /// `#RGBA`, and `oklch(L C H [/ a])`) into SVG 1.1-compatible `rgb(r, g, b)` + optional alpha
    /// so `usvg`/`resvg` never drops modern CSS color values stamped onto detached `<svg>` clones.
    fn split_css_paint(raw: &str) -> (String, Option<String>) {
        fn parse_alpha(tok: &str) -> Option<String> {
            let t = tok.trim();
            if let Some(pct) = t.strip_suffix('%') {
                let v = pct.trim().parse::<f32>().ok()? / 100.0;
                Some(format!("{:.4}", v.clamp(0.0, 1.0)))
            } else {
                let v = t.parse::<f32>().ok()?;
                Some(format!("{:.4}", v.clamp(0.0, 1.0)))
            }
        }
        fn lin_to_srgb_u8(c: f32) -> u8 {
            let c = c.clamp(0.0, 1.0);
            let s = if c <= 0.0031308 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            (s * 255.0).round().clamp(0.0, 255.0) as u8
        }

        let trimmed = raw.trim();
        if let Some(hex) = trimmed.strip_prefix('#') {
            if hex.len() == 8
                && let (Ok(r), Ok(g), Ok(b), Ok(a)) = (
                    u8::from_str_radix(&hex[0..2], 16),
                    u8::from_str_radix(&hex[2..4], 16),
                    u8::from_str_radix(&hex[4..6], 16),
                    u8::from_str_radix(&hex[6..8], 16),
                )
            {
                return (
                    format!("rgb({r}, {g}, {b})"),
                    Some(format!("{:.4}", a as f32 / 255.0)),
                );
            } else if hex.len() == 4
                && let (Ok(r), Ok(g), Ok(b), Ok(a)) = (
                    u8::from_str_radix(&hex[0..1], 16),
                    u8::from_str_radix(&hex[1..2], 16),
                    u8::from_str_radix(&hex[2..3], 16),
                    u8::from_str_radix(&hex[3..4], 16),
                )
            {
                return (
                    format!("rgb({}, {}, {})", r * 17, g * 17, b * 17),
                    Some(format!("{:.4}", (a * 17) as f32 / 255.0)),
                );
            }
        }
        if let Some(inner) = trimmed
            .strip_prefix("rgba(")
            .or_else(|| trimmed.strip_prefix("rgb("))
            .and_then(|s| s.strip_suffix(')'))
        {
            if let Some((rgb_part, a_part)) = inner.split_once('/') {
                let parts: Vec<&str> = rgb_part
                    .split(|c: char| c == ',' || c.is_ascii_whitespace())
                    .filter(|p| !p.is_empty())
                    .collect();
                if parts.len() == 3 {
                    return (
                        format!("rgb({}, {}, {})", parts[0], parts[1], parts[2]),
                        parse_alpha(a_part),
                    );
                }
            }
            let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
            if parts.len() == 4 {
                return (
                    format!("rgb({}, {}, {})", parts[0], parts[1], parts[2]),
                    parse_alpha(parts[3]),
                );
            }
        }
        if let Some(inner) = trimmed
            .strip_prefix("oklch(")
            .and_then(|s| s.strip_suffix(')'))
        {
            let (lch_part, alpha_opt) = match inner.split_once('/') {
                Some((lch, a)) => (lch, parse_alpha(a)),
                None => (inner, None),
            };
            let parts: Vec<&str> = lch_part.split_whitespace().collect();
            if parts.len() >= 3 {
                let l_val = parts[0]
                    .strip_suffix('%')
                    .and_then(|p| p.parse::<f32>().ok().map(|v| v / 100.0))
                    .or_else(|| parts[0].parse::<f32>().ok());
                let c_val = parts[1]
                    .strip_suffix('%')
                    .and_then(|p| p.parse::<f32>().ok().map(|v| v * 0.004))
                    .or_else(|| parts[1].parse::<f32>().ok());
                let h_deg = Self::parse_css_angle_deg(parts[2]);
                if let (Some(l), Some(c), Some(h)) = (l_val, c_val, h_deg) {
                    let hr = h.to_radians();
                    let a = c * hr.cos();
                    let b = c * hr.sin();
                    let l_ = l + 0.39633778 * a + 0.21580376 * b;
                    let m_ = l - 0.10556135 * a - 0.06385417 * b;
                    let s_ = l - 0.08948418 * a - 1.2914855 * b;
                    let ll = l_ * l_ * l_;
                    let mm = m_ * m_ * m_;
                    let ss = s_ * s_ * s_;
                    let r = 4.0767417 * ll - 3.3077116 * mm + 0.23096994 * ss;
                    let g = -1.268438 * ll + 2.6097574 * mm - 0.34131938 * ss;
                    let bl = -0.0041960863 * ll - 0.7034186 * mm + 1.7076147 * ss;
                    return (
                        format!(
                            "rgb({}, {}, {})",
                            lin_to_srgb_u8(r),
                            lin_to_srgb_u8(g),
                            lin_to_srgb_u8(bl)
                        ),
                        alpha_opt,
                    );
                }
            }
        }
        (trimmed.to_owned(), None)
    }

    /// Recursively expands all CSS `var(--name[, fallback])` references using Stylo's cached
    /// resolved custom properties on `addr` (`window.query_cached_resolved_style`), with zero
    /// layout reflow and bounded depth, so `resvg`/`usvg` renders full-color modern CSS-variable SVGs!
    fn resolve_css_var_expr(
        window: &Window,
        addr: TrustedNodeAddress,
        raw: &str,
        depth: u8,
    ) -> String {
        if !raw.contains("var(") || depth >= 8 {
            return raw.to_owned();
        }
        let mut out = String::with_capacity(raw.len());
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if let Some(rel) = raw[i..].find("var(") {
                out.push_str(&raw[i..i + rel]);
                let start = i + rel + 4;
                // Find matching ')' respecting nested parentheses (e.g. `var(--a, var(--b, rgb(1,2,3)))`).
                let mut paren = 1usize;
                let mut j = start;
                while j < bytes.len() && paren > 0 {
                    match bytes[j] {
                        b'(' => paren += 1,
                        b')' => paren -= 1,
                        _ => {},
                    }
                    j += 1;
                }
                if paren != 0 {
                    out.push_str(&raw[i + rel..]);
                    break;
                }
                let inner = raw[start..j - 1].trim();
                let (prop_name, fallback) = match inner.find(',') {
                    Some(comma) => (inner[..comma].trim(), Some(inner[comma + 1..].trim())),
                    None => (inner, None),
                };
                let resolved = if prop_name.starts_with("--")
                    && let Ok(prop_id) = PropertyId::parse_enabled_for_all_content(prop_name)
                {
                    let val = window.query_cached_resolved_style(addr, prop_id);
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        Some(Self::resolve_css_var_expr(window, addr, trimmed, depth + 1))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(v) = resolved {
                    out.push_str(&v);
                } else if let Some(fb) = fallback {
                    out.push_str(&Self::resolve_css_var_expr(window, addr, fb, depth + 1));
                } else {
                    out.push_str(&raw[i + rel..j]);
                }
                i = j;
            } else {
                out.push_str(&raw[i..]);
                break;
            }
        }
        out
    }

    /// Stamps already-computed Stylo CSS `color`, `fill`, `stroke`, `stop-color`, `flood-color`,
    /// `lighting-color`, `opacity`, `fill-opacity`, `stroke-opacity`, `stop-opacity`, and `style`
    /// directly onto the detached clone before `xml_serialize` so `resvg` sees dark-mode stylesheets,
    /// CSS custom properties (`var(...)`), and `currentColor` natively in Rust with ZERO layout reflow!
    fn inline_computed_svg_styles(&self, cx: &mut JSContext, orig_root: &Node, clone_root: &Node) {
        let window = self.owner_window();
        let is_valid_paint = |v: &str| {
            !v.is_empty() && v != "none" && v != "transparent" && v != "rgba(0, 0, 0, 0)"
        };
        let is_default_black = |v: &str| {
            v == "rgb(0, 0, 0)" || v == "#000" || v == "#000000" || v == "black"
        };

        let root_addr = orig_root.to_trusted_node_address();
        let root_color = window.query_cached_resolved_style(
            root_addr,
            PropertyId::NonCustom(LonghandId::Color.into()),
        );

        let orig_iter = orig_root.traverse_preorder(ShadowIncluding::No);
        let clone_iter = clone_root.traverse_preorder(ShadowIncluding::No);
        for (orig_node, clone_node) in orig_iter.zip(clone_iter) {
            let (Some(orig_el), Some(clone_el)) =
                (orig_node.downcast::<Element>(), clone_node.downcast::<Element>())
            else {
                continue;
            };
            let is_root = *orig_node == *orig_root;
            let addr = orig_node.to_trusted_node_address();
            let cs_color = window.query_cached_resolved_style(
                addr,
                PropertyId::NonCustom(LonghandId::Color.into()),
            );
            let inh_color = if is_valid_paint(&cs_color) {
                cs_color.as_str()
            } else {
                root_color.as_str()
            };
            if is_root && is_valid_paint(inh_color) {
                let (rgb_col, _) = Self::split_css_paint(inh_color);
                clone_el.set_attribute(
                    cx,
                    &local_name!("color"),
                    AttrValue::String(rgb_col),
                );
            }

            // 1. Universally expand CSS `var(--...)` in SVG gradient/filter/opacity presentation attributes
            //    (`stop-color`, `flood-color`, `lighting-color`, `color`, `opacity`, `fill-opacity`,
            //    `stroke-opacity`, `stop-opacity`) which `usvg`/`resvg` cannot resolve on its own!
            for (attr_name, opacity_companion) in [
                ("stop-color", Some("stop-opacity")),
                ("flood-color", Some("flood-opacity")),
                ("lighting-color", None),
                ("color", None),
                ("opacity", None),
                ("fill-opacity", None),
                ("stroke-opacity", None),
                ("stop-opacity", None),
            ] {
                let lname = LocalName::from(attr_name);
                if let Some(raw_val) = orig_el
                    .attribute_str_ref(&ns!(), &lname)
                    .map(|a| a.value().as_ref().to_owned())
                {
                    let expanded = if raw_val.contains("var(") {
                        Self::resolve_css_var_expr(&window, addr, &raw_val, 0)
                    } else if raw_val.eq_ignore_ascii_case("currentcolor") && is_valid_paint(inh_color) {
                        inh_color.to_owned()
                    } else {
                        continue;
                    };
                    if !expanded.is_empty() && !expanded.contains("var(") {
                        let (paint_val, alpha_opt) = Self::split_css_paint(&expanded);
                        clone_el.set_attribute(cx, &lname, AttrValue::String(paint_val));
                        if let (Some(alpha), Some(op_attr)) = (alpha_opt, opacity_companion) {
                            let op_lname = LocalName::from(op_attr);
                            if orig_el.attribute_str_ref(&ns!(), &op_lname).is_none() {
                                clone_el.set_attribute(cx, &op_lname, AttrValue::String(alpha));
                            }
                        }
                    }
                }
            }

            let cs_fill = window.query_cached_resolved_style(
                addr,
                PropertyId::NonCustom(LonghandId::Fill.into()),
            );
            let fill_attr = orig_el
                .attribute_str_ref(&ns!(), &local_name!("fill"))
                .map(|a| a.value().as_ref().to_owned());
            let expanded_fill_var = fill_attr
                .as_deref()
                .filter(|a| a.contains("var("))
                .map(|a| Self::resolve_css_var_expr(&window, addr, a, 0))
                .filter(|v| !v.is_empty() && !v.contains("var("));
            let resolved_fill: Option<&str> = match fill_attr.as_deref() {
                Some("none") => None,
                Some(a) if a.eq_ignore_ascii_case("currentcolor") => {
                    is_valid_paint(inh_color).then_some(inh_color)
                },
                Some(a) if a.contains("var(") => {
                    if let Some(ref ev) = expanded_fill_var {
                        Some(ev.as_str())
                    } else if is_valid_paint(&cs_fill) && !is_default_black(&cs_fill) {
                        Some(cs_fill.as_str())
                    } else if is_valid_paint(inh_color) {
                        Some(inh_color)
                    } else {
                        None
                    }
                },
                None => {
                    if cs_fill == "none" {
                        Some("none")
                    } else if is_valid_paint(&cs_fill)
                        && (!is_default_black(&cs_fill) || is_default_black(inh_color))
                    {
                        Some(cs_fill.as_str())
                    } else if is_root && is_valid_paint(inh_color) && !is_default_black(inh_color) {
                        Some(inh_color)
                    } else {
                        None
                    }
                },
                _ => None,
            };
            if let Some(rf) = resolved_fill {
                let (rgb_fill, alpha_opt) = Self::split_css_paint(rf);
                clone_el.set_attribute(
                    cx,
                    &local_name!("fill"),
                    AttrValue::String(rgb_fill),
                );
                if let Some(alpha) = alpha_opt
                    && orig_el
                        .attribute_str_ref(&ns!(), &local_name!("fill-opacity"))
                        .is_none()
                {
                    clone_el.set_attribute(
                        cx,
                        &local_name!("fill-opacity"),
                        AttrValue::String(alpha),
                    );
                }
            }

            let cs_stroke = window.query_cached_resolved_style(
                addr,
                PropertyId::NonCustom(LonghandId::Stroke.into()),
            );
            let stroke_attr = orig_el
                .attribute_str_ref(&ns!(), &local_name!("stroke"))
                .map(|a| a.value().as_ref().to_owned());
            let expanded_stroke_var = stroke_attr
                .as_deref()
                .filter(|a| a.contains("var("))
                .map(|a| Self::resolve_css_var_expr(&window, addr, a, 0))
                .filter(|v| !v.is_empty() && !v.contains("var("));
            let resolved_stroke: Option<&str> = match stroke_attr.as_deref() {
                Some("none") => None,
                Some(a) if a.eq_ignore_ascii_case("currentcolor") => {
                    if is_valid_paint(&cs_stroke) && !is_default_black(&cs_stroke) {
                        Some(cs_stroke.as_str())
                    } else if is_valid_paint(inh_color) {
                        Some(inh_color)
                    } else {
                        None
                    }
                },
                Some(a) if a.contains("var(") => {
                    if let Some(ref ev) = expanded_stroke_var {
                        Some(ev.as_str())
                    } else if is_valid_paint(&cs_stroke) {
                        Some(cs_stroke.as_str())
                    } else if is_valid_paint(inh_color) {
                        Some(inh_color)
                    } else {
                        None
                    }
                },
                None if is_valid_paint(&cs_stroke) => Some(cs_stroke.as_str()),
                _ => None,
            };
            if let Some(rs) = resolved_stroke {
                let (rgb_stroke, alpha_opt) = Self::split_css_paint(rs);
                clone_el.set_attribute(
                    cx,
                    &local_name!("stroke"),
                    AttrValue::String(rgb_stroke),
                );
                if let Some(alpha) = alpha_opt
                    && orig_el
                        .attribute_str_ref(&ns!(), &local_name!("stroke-opacity"))
                        .is_none()
                {
                    clone_el.set_attribute(
                        cx,
                        &local_name!("stroke-opacity"),
                        AttrValue::String(alpha),
                    );
                }
            }

            if let Some(style_attr) = orig_el
                .attribute_str_ref(&ns!(), &local_name!("style"))
                .map(|a| a.value().as_ref().to_owned())
                && style_attr.contains("var(")
            {
                let out = Self::resolve_css_var_expr(&window, addr, &style_attr, 0);
                clone_el.set_attribute(cx, &local_name!("style"), AttrValue::String(out));
            }
        }
    }

    /// Clones any same-document SVG paint/clip/mask/filter definition (`url(#id)`) referenced from
    /// inside this `<svg>` whose `#id` lives in a sibling `<svg>` in the same document.
    fn inline_cross_svg_url_refs(&self, cx: &mut JSContext, root_node: &Node) {
        let mut local_ids = FxHashSet::default();
        let mut wanted_ids = Vec::new();
        for node in root_node.traverse_preorder(ShadowIncluding::No) {
            let Some(el) = node.downcast::<Element>() else {
                continue;
            };
            if let Some(id_attr) = el.attribute_str_ref(&ns!(), &local_name!("id")) {
                local_ids.insert(id_attr.value().as_ref().to_owned());
            }
            for attr_name in ["fill", "stroke", "clip-path", "mask", "filter"] {
                let lname = LocalName::from(attr_name);
                if let Some(a) = el.attribute_str_ref(&ns!(), &lname) {
                    let s = a.value();
                    let val: &str = s.as_ref();
                    if let Some(rest) = val.trim().strip_prefix("url(#")
                        && let Some(end) = rest.find(')')
                    {
                        let id = rest[..end].trim().trim_matches(|c| c == '"' || c == '\'');
                        if !id.is_empty() {
                            wanted_ids.push(id.to_owned());
                        }
                    }
                }
            }
        }
        if wanted_ids.is_empty() {
            return;
        }
        let document = self.upcast::<Node>().owner_doc();
        for id in wanted_ids {
            if !local_ids.insert(id.clone()) {
                continue;
            }
            let id_dom = DOMString::from(id);
            let referenced = document
                .GetElementById(cx, id_dom.clone())
                .or_else(|| {
                    self.upcast::<Node>()
                        .containing_shadow_root()
                        .and_then(|sr| sr.upcast::<DocumentFragment>().GetElementById(cx, id_dom))
                });
            let Some(referenced_el) = referenced else {
                continue;
            };
            let referenced_node = referenced_el.upcast::<Node>();
            if !referenced_node
                .inclusive_ancestors_unrooted(cx.no_gc(), ShadowIncluding::No)
                .any(|a| a.is::<SVGSVGElement>())
            {
                continue;
            }
            let cloned = Node::clone(
                cx,
                referenced_node,
                None,
                CloneChildrenFlag::CloneChildren,
                None,
            );
            self.inline_computed_svg_styles(cx, referenced_node, &cloned);
            let _ = root_node.AppendChild(cx, &cloned);
        }
    }

    fn process_use_elements(&self, cx: &mut JSContext, root_node: &Node) {
        for node in root_node.traverse_preorder(ShadowIncluding::No) {
            if let Some(element) = node.downcast::<Element>() &&
                element.local_name() == &local_name!("use")
            {
                self.process_single_use_element(cx, element, root_node)
            }
        }
    }

    fn process_single_use_element(
        &self,
        cx: &mut JSContext,
        use_element: &Element,
        root_node: &Node,
    ) {
        let mut href = use_element.get_string_attribute(&local_name!("href"));
        if href.is_empty() {
            if let Some(xh) = use_element
                .attribute_str_ref(&ns!(xlink), &local_name!("href"))
                .map(|a| DOMString::from(a.value().as_ref()))
                .or_else(|| {
                    use_element
                        .attribute_str_ref(&ns!(), &LocalName::from("xlink:href"))
                        .map(|a| DOMString::from(a.value().as_ref()))
                })
            {
                use_element.set_attribute(cx, &local_name!("href"), AttrValue::String(xh.to_string()));
                href = xh;
            }
        }
        let href_str = href.str();
        let Some((url_part, frag_part)) = href_str.split_once('#') else {
            return;
        };
        if frag_part.is_empty() {
            return;
        }
        let id_string = DOMString::from(frag_part);
        let document = self.upcast::<Node>().owner_doc();

        // External same-origin SVG sprite `<use href="/path/sprite.svg?v=...#id">`:
        // fetch once via Servo's native HTTP/3 + Cookie + DiskCache stack, cache parsed XML,
        // inline referenced `#id` into the detached clone, and invalidate on arrival!
        if !url_part.is_empty() {
            let Ok(full_url) = document.encoding_parse_a_url(url_part) else {
                return;
            };
            if full_url.origin() != *document.origin().immutable() {
                return;
            }
            let cache_key = full_url.as_str().to_owned();
            let cached_xml = {
                let mut cache = EXTERNAL_SVG_SPRITES.lock().unwrap();
                match cache.get_mut(&cache_key) {
                    Some(CachedSprite::Ready(xml)) => Some(xml.clone()),
                    Some(CachedSprite::Failed) => return,
                    Some(CachedSprite::Loading(waiters)) => {
                        waiters.push(Trusted::new(self));
                        return;
                    },
                    None => {
                        cache.insert(cache_key.clone(), CachedSprite::Loading(vec![Trusted::new(self)]));
                        None
                    },
                }
            };
            let Some(xml) = cached_xml else {
                let window = self.owner_window();
                let global = self.owner_global();
                let claimed_url = ensure_blob_referenced_by_url_is_kept_alive(&global, full_url);
                let req = create_a_potential_cors_request_with_claim(
                    Some(window.webview_id()),
                    claimed_url,
                    Destination::Image,
                    None,
                    None,
                    global.get_referrer(),
                )
                .policy_container(global.policy_container())
                .client(global.request_client(None))
                .initiator(Initiator::Link)
                .origin(document.origin().immutable().clone())
                .referrer_policy(document.get_referrer_policy());
                document.fetch_background(
                    req,
                    ExternalSvgSpriteFetch {
                        cache_key,
                        body: BytesMut::new(),
                    },
                );
                return;
            };
            let window = self.owner_window();
            let loader = DocumentLoader::new(&document.loader());
            let sprite_doc = Document::new(
                cx,
                &window,
                HasBrowsingContext::No,
                Some(full_url.clone()),
                None,
                document.origin().clone(),
                IsHTMLDocument::NonHTMLDocument,
                "image/svg+xml".parse().ok(),
                None,
                DocumentActivity::Inactive,
                loader,
                None,
                None,
                false,
                false,
                Some(document.insecure_requests_policy()),
                document.has_trustworthy_ancestor_or_current_origin(),
                document.custom_element_reaction_stack(),
                document.creation_sandboxing_flag_set(),
                document.pipeline_id(),
                document.image_cache(),
            );
            ServoParser::parse_xml_document(cx, &sprite_doc, Some(DOMString::from(xml)), full_url, None);
            sprite_doc.update_the_current_document_readiness(cx, DocumentReadyState::Complete);
            if let Some(referenced_el) = sprite_doc.GetElementById(cx, id_string.clone()) {
                let svg_ns = Some(DOMString::from("http://www.w3.org/2000/svg"));
                let container: DomRoot<Node> = match document.CreateElementNS(
                    cx,
                    svg_ns,
                    DOMString::from("defs"),
                    StringOrElementCreationOptions::ElementCreationOptions(Default::default()),
                ) {
                    Ok(defs_el) => {
                        let _ = root_node.AppendChild(cx, defs_el.upcast::<Node>());
                        DomRoot::from_ref(defs_el.upcast::<Node>())
                    },
                    Err(_) => DomRoot::from_ref(root_node),
                };
                // Clone any `<defs>` children from the external sprite so internal gradients,
                // masks, and clipPaths referenced by `#frag_part` resolve in `resvg`.
                for node in sprite_doc
                    .upcast::<Node>()
                    .traverse_preorder(ShadowIncluding::No)
                {
                    if let Some(el) = node.downcast::<Element>()
                        && el.local_name() == &local_name!("defs")
                    {
                        for child in el.upcast::<Node>().children() {
                            let c = Node::clone(
                                cx,
                                &child,
                                Some(&document),
                                CloneChildrenFlag::CloneChildren,
                                None,
                            );
                            let _ = container.AppendChild(cx, &c);
                        }
                    }
                }
                let cloned = Node::clone(
                    cx,
                    referenced_el.upcast::<Node>(),
                    Some(&document),
                    CloneChildrenFlag::CloneChildren,
                    None,
                );
                // Resolve any `var(--...)` custom properties in the external sprite using the
                // host `<svg>` element's computed custom-property scope.
                let host_addr = self.upcast::<Node>().to_trusted_node_address();
                for desc in cloned.traverse_preorder(ShadowIncluding::No) {
                    if let Some(del) = desc.downcast::<Element>() {
                        for attr_name in ["fill", "stroke", "stop-color", "style"] {
                            let lname = LocalName::from(attr_name);
                            if let Some(raw) = del
                                .attribute_str_ref(&ns!(), &lname)
                                .map(|a| a.value().as_ref().to_owned())
                                && raw.contains("var(")
                            {
                                let expanded =
                                    Self::resolve_css_var_expr(&window, host_addr, &raw, 0);
                                if !expanded.contains("var(") {
                                    let (paint, _) = Self::split_css_paint(&expanded);
                                    del.set_attribute(cx, &lname, AttrValue::String(paint));
                                }
                            }
                        }
                    }
                }
                let _ = container.AppendChild(cx, &cloned);
                use_element.set_attribute(
                    cx,
                    &local_name!("href"),
                    AttrValue::String(format!("#{frag_part}")),
                );
            }
            return;
        }

        let referenced_element = document
            .GetElementById(cx, id_string.clone())
            .or_else(|| {
                self.upcast::<Node>()
                    .containing_shadow_root()
                    .and_then(|sr| sr.upcast::<DocumentFragment>().GetElementById(cx, id_string))
            });
        let Some(referenced_element) = referenced_element else {
            return;
        };
        let referenced_node = referenced_element.upcast::<Node>();

        // Don't use this node if it doesn't have an `<svg>` ancestor.
        if !referenced_node
            .inclusive_ancestors_unrooted(cx.no_gc(), ShadowIncluding::No)
            .any(|ancestor| ancestor.is::<SVGSVGElement>())
        {
            return;
        };

        // Don't use this node if it already exists within the same `<svg>` element.
        if referenced_node
            .inclusive_ancestors_unrooted(cx.no_gc(), ShadowIncluding::No)
            .any(|ancestor| *ancestor == self.upcast())
        {
            return;
        };

        let cloned_node = Node::clone(
            cx,
            referenced_node,
            None,
            CloneChildrenFlag::CloneChildren,
            None,
        );
        self.inline_computed_svg_styles(cx, referenced_node, &cloned_node);
        let _ = root_node.AppendChild(cx, &cloned_node);
    }

    pub(crate) fn invalidate_cached_serialized_subtree_and_rasterization_result(&self, no_gc: &NoGC) {
        let owner_window = self.owner_window();
        owner_window
            .image_cache()
            .evict_rasterized_image(&self.uuid);
        if let Some(Ok(url)) = &*self.cached_serialized_data_url.borrow() {
            owner_window.layout_mut().remove_cached_image(url);
            owner_window.image_cache().evict_completed_image(
                url,
                owner_window.origin().immutable(),
                &None,
            );
        }

        *self.cached_serialized_data_url.borrow_mut() = None;
        self.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
    }

    /// Parses a CSS sRGB color token (`#RGB`, `#RRGGBB`, `rgb(r, g, b)`, `rgba(r, g, b, a)`).
    fn parse_css_srgb(tok: &str) -> Option<(f32, f32, f32)> {
        let s = tok.trim();
        if let Some(hex) = s.strip_prefix('#') {
            if hex.len() == 6 {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()? as f32;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()? as f32;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()? as f32;
                return Some((r, g, b));
            } else if hex.len() == 3 {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? as f32 * 17.0;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? as f32 * 17.0;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? as f32 * 17.0;
                return Some((r, g, b));
            }
        } else if let Some(inner) = s
            .strip_prefix("rgb(")
            .or_else(|| s.strip_prefix("rgba("))
            .and_then(|v| v.strip_suffix(')'))
        {
            let parts: Vec<&str> = inner
                .split(|c| c == ',' || c == '/' || char_is_whitespace(c))
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() >= 3 {
                let r: f32 = parts[0].parse().ok()?;
                let g: f32 = parts[1].parse().ok()?;
                let b: f32 = parts[2].parse().ok()?;
                return Some((r.clamp(0.0, 255.0), g.clamp(0.0, 255.0), b.clamp(0.0, 255.0)));
            }
        }
        None
    }

    fn parse_css_angle_deg(tok: &str) -> Option<f32> {
        let s = tok.trim();
        if let Some(v) = s.strip_suffix("deg") {
            v.trim().parse::<f32>().ok()
        } else if let Some(v) = s.strip_suffix("turn") {
            v.trim().parse::<f32>().ok().map(|t| t * 360.0)
        } else if let Some(v) = s.strip_suffix("rad") {
            v.trim().parse::<f32>().ok().map(|r| r.to_degrees())
        } else if let Some(v) = s.strip_suffix('%') {
            v.trim().parse::<f32>().ok().map(|p| p * 3.6)
        } else {
            None
        }
    }

    /// Parses CSS `conic-gradient(...)` color stops into `(angle_deg, (r, g, b))` sorted stops.
    fn parse_conic_gradient_stops(style: &str) -> Option<Vec<(f32, (f32, f32, f32))>> {
        let start = style.find("conic-gradient(")?;
        let rest = &style[start + "conic-gradient(".len()..];
        let mut depth = 1usize;
        let mut end = None;
        for (i, ch) in rest.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                },
                _ => {},
            }
        }
        let body = &rest[..end?];
        let mut items = Vec::new();
        let mut d = 0usize;
        let mut last = 0usize;
        for (i, ch) in body.char_indices() {
            match ch {
                '(' => d += 1,
                ')' => d = d.saturating_sub(1),
                ',' if d == 0 => {
                    items.push(body[last..i].trim());
                    last = i + 1;
                },
                _ => {},
            }
        }
        items.push(body[last..].trim());

        let mut raw: Vec<(Option<f32>, (f32, f32, f32))> = Vec::new();
        for item in items {
            if item.is_empty()
                || item.starts_with("from ")
                || item.starts_with("at ")
                || item.starts_with("in ")
            {
                continue;
            }
            let (col_str, after_col) = if let Some(_p_open) = item.find('(') {
                let p_close = item.find(')')?;
                (&item[..=p_close], item[p_close + 1..].trim())
            } else {
                let mut sp = item.splitn(2, char_is_whitespace);
                (sp.next().unwrap_or(""), sp.next().unwrap_or("").trim())
            };
            let rgb = Self::parse_css_srgb(col_str)?;
            let angles: Vec<f32> = after_col
                .split_whitespace()
                .filter_map(Self::parse_css_angle_deg)
                .collect();
            if angles.is_empty() {
                raw.push((None, rgb));
            } else {
                for a in angles {
                    raw.push((Some(a), rgb));
                }
            }
        }
        if raw.len() < 2 {
            return None;
        }
        if raw[0].0.is_none() {
            raw[0].0 = Some(0.0);
        }
        let last_idx = raw.len() - 1;
        if raw[last_idx].0.is_none() {
            raw[last_idx].0 = Some(360.0);
        }
        let mut i = 0;
        while i < raw.len() {
            if raw[i].0.is_none() {
                let prev = i - 1;
                let mut next = i + 1;
                while next < raw.len() && raw[next].0.is_none() {
                    next += 1;
                }
                let a0 = raw[prev].0.unwrap_or(0.0);
                let a1 = raw[next].0.unwrap_or(360.0);
                let span = (next - prev) as f32;
                for k in (prev + 1)..next {
                    raw[k].0 = Some(a0 + (a1 - a0) * ((k - prev) as f32 / span));
                }
                i = next;
            } else {
                i += 1;
            }
        }
        Some(raw.into_iter().map(|(a, c)| (a.unwrap_or(0.0), c)).collect())
    }

    fn sample_conic_stops(stops: &[(f32, (f32, f32, f32))], deg: f32) -> (u8, u8, u8) {
        if deg <= stops[0].0 {
            let (r, g, b) = stops[0].1;
            return (r.round() as u8, g.round() as u8, b.round() as u8);
        }
        for win in stops.windows(2) {
            let (a0, c0) = win[0];
            let (a1, c1) = win[1];
            if deg <= a1 {
                let t = if (a1 - a0).abs() < 1e-4 {
                    1.0
                } else {
                    ((deg - a0) / (a1 - a0)).clamp(0.0, 1.0)
                };
                let r = c0.0 + (c1.0 - c0.0) * t;
                let g = c0.1 + (c1.1 - c0.1) * t;
                let b = c0.2 + (c1.2 - c0.2) * t;
                return (r.round() as u8, g.round() as u8, b.round() as u8);
            }
        }
        let (r, g, b) = stops[stops.len() - 1].1;
        (r.round() as u8, g.round() as u8, b.round() as u8)
    }

    fn expand_foreign_object_conic_gradients(&self, cx: &mut JSContext, root_node: &Node) {
        let mut targets = Vec::new();
        for node in root_node.traverse_preorder(ShadowIncluding::No) {
            if let Some(el) = node.downcast::<Element>() {
                if (&**el.local_name()).eq_ignore_ascii_case("foreignobject") {
                    targets.push(DomRoot::from_ref(el));
                }
            }
        }
        if targets.is_empty() {
            return;
        }
        let doc = self.owner_document();
        let svg_ns = Some(DOMString::from("http://www.w3.org/2000/svg"));
        for fo in targets {
            let mut stops_opt = None;
            for desc in fo.upcast::<Node>().traverse_preorder(ShadowIncluding::No) {
                if let Some(del) = desc.downcast::<Element>()
                    && let Some(st) = del
                        .attribute_str_ref(&ns!(), &local_name!("style"))
                        .map(|a| a.value().as_ref().to_owned())
                    && st.contains("conic-gradient(")
                {
                    stops_opt = Self::parse_conic_gradient_stops(&st);
                    if stops_opt.is_some() {
                        break;
                    }
                }
            }
            let Some(stops) = stops_opt else {
                continue;
            };
            let parse_num = |attr: &LocalName, default: f32| -> f32 {
                fo.attribute_str_ref(&ns!(), attr)
                    .and_then(|a| a.value().trim().trim_end_matches("px").parse::<f32>().ok())
                    .unwrap_or(default)
            };
            let x = parse_num(&local_name!("x"), 0.0);
            let y = parse_num(&local_name!("y"), 0.0);
            let w = parse_num(&local_name!("width"), 24.0).max(1.0);
            let h = parse_num(&local_name!("height"), 24.0).max(1.0);
            let cx_pt = x + w * 0.5;
            let cy_pt = y + h * 0.5;
            let radius = (w * w + h * h).sqrt();

            let Ok(g_el) = doc.CreateElementNS(
                cx,
                svg_ns.clone(),
                DOMString::from("g"),
                StringOrElementCreationOptions::ElementCreationOptions(Default::default()),
            ) else {
                continue;
            };
            for copy_attr in ["transform", "style", "filter", "clip-path", "opacity"] {
                let lname = LocalName::from(copy_attr);
                if let Some(val) = fo
                    .attribute_str_ref(&ns!(), &lname)
                    .map(|a| a.value().as_ref().to_owned())
                {
                    g_el.set_attribute(cx, &lname, AttrValue::String(val));
                }
            }

            let slices = 72usize;
            let step = 360.0 / slices as f32;
            for i in 0..slices {
                let a0 = i as f32 * step;
                let a1 = a0 + step + 0.5;
                let mid = (a0 + step * 0.5) % 360.0;
                let (r, g, b) = Self::sample_conic_stops(&stops, mid);
                let r0 = a0.to_radians();
                let r1 = a1.to_radians();
                let x0 = cx_pt + radius * r0.sin();
                let y0 = cy_pt - radius * r0.cos();
                let x1 = cx_pt + radius * r1.sin();
                let y1 = cy_pt - radius * r1.cos();
                let d = format!(
                    "M{cx_pt:.2} {cy_pt:.2}L{x0:.2} {y0:.2}L{x1:.2} {y1:.2}Z"
                );
                if let Ok(path_el) = doc.CreateElementNS(
                    cx,
                    svg_ns.clone(),
                    DOMString::from("path"),
                    StringOrElementCreationOptions::ElementCreationOptions(Default::default()),
                ) {
                    path_el.set_attribute(cx, &local_name!("d"), AttrValue::String(d));
                    path_el.set_attribute(
                        cx,
                        &local_name!("fill"),
                        AttrValue::String(format!("#{r:02x}{g:02x}{b:02x}")),
                    );
                    path_el.set_attribute(
                        cx,
                        &local_name!("stroke"),
                        AttrValue::String("none".into()),
                    );
                    let _ = g_el.upcast::<Node>().AppendChild(cx, path_el.upcast());
                }
            }
            if let Some(parent) = fo.upcast::<Node>().GetParentNode() {
                let _ = parent.ReplaceChild(cx, g_el.upcast(), fo.upcast());
            }
        }
    }

    /// Pure read-only parser for SVG `viewBox` (`min-x min-y width height`) returning `(x, y, w, h)`.
    fn parse_view_box_rect_str(view_box_str: &str) -> Option<(f64, f64, f64, f64)> {
        let mut iter = view_box_str
            .split(|c| char_is_whitespace(c) || c == ',')
            .filter(|part| !part.is_empty());
        let min_x = iter.next().and_then(|s| parse_double(s).ok())?;
        let min_y = iter.next().and_then(|s| parse_double(s).ok())?;
        let width = iter.next().and_then(|s| parse_double(s).ok())?;
        let height = iter.next().and_then(|s| parse_double(s).ok())?;
        if iter.next().is_none() && width >= 0.0 && height >= 0.0 {
            Some((min_x, min_y, width, height))
        } else {
            None
        }
    }

    fn current_view_box_rect(&self) -> (f64, f64, f64, f64) {
        let el = self.upcast::<Element>();
        el.attribute_str_ref(&ns!(), &local_name!("viewBox"))
            .or_else(|| el.attribute_str_ref(&ns!(), &LocalName::from("viewbox")))
            .and_then(|a| Self::parse_view_box_rect_str(a.value().as_ref()))
            .unwrap_or((0.0, 0.0, 0.0, 0.0))
    }

    /// Pure read-only parser for SVG `viewBox` (`min-x min-y width height`) usable safely from
    /// both script mutations and Rayon layout workers (fixes `cloneNode(true)` SVGs where
    /// `parse_plain_attribute` never ran on cloned attributes).
    fn parse_view_box_ratio_str(view_box_str: &str) -> Option<f32> {
        let (_, _, width, height) = Self::parse_view_box_rect_str(view_box_str)?;
        if width <= 0f64 || height <= 0f64 {
            return None;
        }
        Some(width as f32 / height as f32)
    }

    /// <https://www.w3.org/TR/SVG11/coords.html#ViewBoxAttribute>
    pub fn ratio_from_view_box(&self, view_box: Option<&DOMString>) -> Option<f32> {
        let view_box = view_box?;

        let view_box_str = view_box.str();
        let mut iter = view_box_str
            .split(|c| char_is_whitespace(c) || c == ',')
            .filter(|part| !part.is_empty());
        let _min_x = iter.next().and_then(|string| parse_double(string).ok())?;
        let _min_y = iter.next().and_then(|string| parse_double(string).ok())?;

        let width = iter.next().and_then(|string| parse_double(string).ok())?;
        if width == 0f64 {
            return None;
        }
        let height = iter.next().and_then(|string| parse_double(string).ok())?;
        if height == 0f64 {
            return None;
        }
        if width < 0f64 || height < 0f64 {
            Console::error_to_console(
                &self.global(),
                "ViewBox does not have valid dimension".into(),
            );
            return None;
        }

        if iter.next().is_none() {
            Some(width as f32 / height as f32)
        } else {
            None
        }
    }
}

impl<'dom> LayoutDom<'dom, SVGSVGElement> {
    pub(crate) fn data(self) -> SVGElementData<'dom> {
        let svg_id = self.unsafe_get().uuid;
        let element = self.upcast::<Element>();
        let width = element.get_attr_for_layout(&ns!(), &local_name!("width"));
        let height = element.get_attr_for_layout(&ns!(), &local_name!("height"));
        // Read-only fallback to raw `viewBox`/`viewbox` attribute when `cloneNode(true)` copied
        // attributes without invoking `parse_plain_attribute` — ensures `has_viewbox == true` and
        // preserves aspect ratio instead of clipping 24×24 icons inside 12×12 / 14×14 boxes!
        let view_box_ratio = self.unsafe_get().viewbox_ratio.get().or_else(|| {
            let attr = element
                .get_attr_for_layout(&ns!(), &local_name!("viewBox"))
                .or_else(|| element.get_attr_for_layout(&ns!(), &LocalName::from("viewbox")))?;
            SVGSVGElement::parse_view_box_ratio_str(&**attr)
        });
        SVGElementData {
            source: self
                .unsafe_get()
                .cached_serialized_data_url
                .borrow()
                .clone(),
            width,
            height,
            view_box_ratio,
            svg_id,
        }
    }
}

impl SVGSVGElementMethods<crate::DomTypeHolder> for SVGSVGElement {
    fn ViewBox(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedRect> {
        let (x, y, w, h) = self.current_view_box_rect();
        if let Some(existing) = self.viewbox_rect.get() {
            existing.update(x, y, w, h);
            return existing;
        }
        let rect = SVGAnimatedRect::new(cx, &self.global(), x, y, w, h);
        self.viewbox_rect.set(Some(&rect));
        rect
    }
}

impl VirtualMethods for SVGSVGElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
    }

    fn attribute_mutated(
        &self,
        cx: &mut js::context::JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);

        self.invalidate_cached_serialized_subtree_and_rasterization_result(cx.no_gc());
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("width") | &local_name!("height") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match *name {
            local_name!("width") | local_name!("height") => {
                let value = &value.str();
                let parser = &mut Parser::new(value);
                let doc = self.owner_document();
                let url = doc.url().into_url().into();
                let context = ParserContext::new(
                    Origin::Author,
                    &url,
                    None,
                    ParsingMode::ALLOW_UNITLESS_LENGTH,
                    doc.quirks_mode(),
                    /* namespaces = */ Default::default(),
                    None,
                    None,
                    /* attr_taint = */ Default::default(),
                );
                let val = LengthPercentage::parse_quirky(
                    &context,
                    parser,
                    style::values::specified::AllowQuirks::Always,
                );
                AttrValue::LengthPercentage(value.to_string(), val.ok())
            },

            local_name!("viewBox") => {
                let viewbox_ratio = self.ratio_from_view_box(Some(&value));
                self.viewbox_ratio.set(viewbox_ratio);
                self.super_type()
                    .unwrap()
                    .parse_plain_attribute(name, value)
            },
            _ if (&**name).eq_ignore_ascii_case("viewbox") => {
                let viewbox_ratio = self.ratio_from_view_box(Some(&value));
                self.viewbox_ratio.set(viewbox_ratio);
                self.super_type()
                    .unwrap()
                    .parse_plain_attribute(name, value)
            },
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn children_changed(&self, cx: &mut JSContext, mutation: &ChildrenMutation) {
        if let Some(super_type) = self.super_type() {
            super_type.children_changed(cx, mutation);
        }

        self.invalidate_cached_serialized_subtree_and_rasterization_result(cx.no_gc());
    }

    fn unbind_from_tree(&self, cx: &mut js::context::JSContext, context: &UnbindContext<'_>) {
        if let Some(s) = self.super_type() {
            s.unbind_from_tree(cx, context);
        }

        self.invalidate_cached_serialized_subtree_and_rasterization_result(cx.no_gc());
    }
}
