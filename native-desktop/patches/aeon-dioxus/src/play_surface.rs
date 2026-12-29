//! Headless PlaySurface compound component wired to [`aeon_core::layout`] and
//! [`aeon_core::anatomy::play_surface`] (`data-aeon-scope="play"`).
//!
//! Projects responsive [`LayoutMode`] (`wide | compact`) and [`LayoutComposition`]
//! (`split | stack | overlay`) onto `data-aeon-layout-*` attributes, and maps normalized
//! `0..=100` coordinates ([`NormRect`], [`NormPoint`], [`NormOrigin`]) onto CSS custom
//! properties (`--aeon-play-*`, `--aeon-entity-*`).

use aeon_core::{
    anatomy::play_surface as ps, part_attrs, AttrOptions, LayoutComposition, LayoutMode,
    NormOrigin, NormPoint, NormRect,
};
use dioxus::prelude::*;

use crate::dom::{merge_style_attr, use_layout_mode_observer};
use crate::hooks::use_synced_prop;

#[derive(Clone, Copy)]
pub struct PlaySurfaceHandle {
    mode: Signal<LayoutMode>,
    composition: Signal<LayoutComposition>,
    origin: Signal<NormOrigin>,
}

impl PlaySurfaceHandle {
    pub fn mode(&self) -> LayoutMode {
        (self.mode)()
    }

    pub fn composition(&self) -> LayoutComposition {
        (self.composition)()
    }

    pub fn origin(&self) -> NormOrigin {
        (self.origin)()
    }
}

pub fn use_play_surface_context() -> PlaySurfaceHandle {
    use_context::<PlaySurfaceHandle>()
}

pub fn try_use_play_surface_context() -> Option<PlaySurfaceHandle> {
    try_use_context::<PlaySurfaceHandle>()
}

#[component]
pub fn Root(
    #[props(default)] mode: Option<LayoutMode>,
    #[props(default)] composition: LayoutComposition,
    #[props(default)] origin: NormOrigin,
    #[props(default = true)] observe_layout_mode: bool,
    #[props(default)] compact_query: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let mut mode_sig = use_signal(move || mode.unwrap_or(LayoutMode::Wide));
    let comp_sig = use_synced_prop(composition);
    let origin_sig = use_synced_prop(origin);

    use_effect(use_reactive((&mode,), move |(next,)| {
        if let Some(m) = next {
            if *mode_sig.peek() != m {
                mode_sig.set(m);
            }
        }
    }));

    use_layout_mode_observer(
        compact_query,
        mode.is_none() && observe_layout_mode,
        Callback::new(move |next| {
            if *mode_sig.peek() != next {
                mode_sig.set(next);
            }
        }),
    );

    let ctx = use_context_provider(|| PlaySurfaceHandle {
        mode: mode_sig,
        composition: comp_sig,
        origin: origin_sig,
    });
    let attrs = part_attrs(ps::SCOPE, ps::ROOT, AttrOptions::new());

    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-layout-mode": ctx.mode().as_str(),
            "data-aeon-layout-composition": ctx.composition().as_str(),
            "data-aeon-origin": ctx.origin().as_str(),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Mat(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = try_use_play_surface_context();
    let attrs = part_attrs(ps::SCOPE, ps::MAT, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-layout-mode": ctx.map(|c| c.mode().as_str()),
            "data-aeon-layout-composition": ctx.map(|c| c.composition().as_str()),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Region(
    #[props(default)] bounds: Option<NormRect>,
    #[props(default)] origin: Option<NormOrigin>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = try_use_play_surface_context();
    let resolved_origin = origin
        .or_else(|| ctx.map(|c| c.origin()))
        .unwrap_or(NormOrigin::BottomLeft);
    let style_prefix = bounds.map(|b| {
        let left = b.x_min.clamp(0.0, 100.0);
        let width = (b.x_max - b.x_min).clamp(0.0, 100.0);
        let top = match resolved_origin {
            NormOrigin::TopLeft => b.y_min.clamp(0.0, 100.0),
            NormOrigin::BottomLeft => (100.0 - b.y_max).clamp(0.0, 100.0),
        };
        let height = (b.y_max - b.y_min).clamp(0.0, 100.0);
        format!(
            "--aeon-play-left: {left}%; --aeon-play-top: {top}%; --aeon-play-width: {width}%; --aeon-play-height: {height}%;"
        )
    });
    let has_bounds = bounds.is_some();
    let (merged_style, rest_attrs) = merge_style_attr(style_prefix, attributes);
    let attrs = part_attrs(ps::SCOPE, ps::REGION, AttrOptions::new());
    rsx! {
        div {
            style: merged_style,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-positioned": has_bounds.then_some("true"),
            ..rest_attrs,
            {children}
        }
    }
}

#[component]
pub fn Entity(
    #[props(default)] position: Option<NormPoint>,
    #[props(default)] origin: Option<NormOrigin>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = try_use_play_surface_context();
    let resolved_origin = origin
        .or_else(|| ctx.map(|c| c.origin()))
        .unwrap_or(NormOrigin::BottomLeft);
    let style_prefix = position.map(|p| {
        let x = p.x.clamp(0.0, 100.0);
        let y = match resolved_origin {
            NormOrigin::TopLeft => p.y.clamp(0.0, 100.0),
            NormOrigin::BottomLeft => (100.0 - p.y).clamp(0.0, 100.0),
        };
        format!("--aeon-entity-x: {x}%; --aeon-entity-y: {y}%;")
    });
    let (merged_style, rest_attrs) = merge_style_attr(style_prefix, attributes);
    let attrs = part_attrs(ps::SCOPE, ps::ENTITY, AttrOptions::new());
    rsx! {
        div {
            style: merged_style,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..rest_attrs,
            {children}
        }
    }
}
