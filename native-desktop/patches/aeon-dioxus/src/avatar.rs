//! Headless Avatar compound component (`idle | loading | loaded | error` + `Badge` presence).

use aeon_core::{anatomy::avatar as av, part_attrs, AttrOptions};
use dioxus::prelude::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AvatarStatus {
    #[default]
    Idle,
    Loading,
    Loaded,
    Error,
}

impl AvatarStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::Loaded => "loaded",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PresenceStatus {
    #[default]
    Idle,
    Active,
    Away,
    Busy,
    Offline,
}

impl PresenceStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Active => "active",
            Self::Away => "away",
            Self::Busy => "busy",
            Self::Offline => "offline",
        }
    }
}

#[derive(Clone, Copy)]
struct AvatarCtx {
    status: Signal<AvatarStatus>,
}

#[component]
pub fn Root(
    #[props(default)] initial_status: AvatarStatus,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let status = use_signal(|| initial_status);
    let ctx = use_context_provider(|| AvatarCtx { status });
    let attrs = part_attrs(
        av::SCOPE,
        av::ROOT,
        AttrOptions::new().state((ctx.status)().as_str()),
    );

    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Image(
    #[props(into)] src: String,
    #[props(into)] alt: String,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let mut ctx = use_context::<AvatarCtx>();
    let attrs = part_attrs(av::SCOPE, av::IMAGE, AttrOptions::new());
    rsx! {
        img {
            src: src,
            alt: alt,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            onload: move |_| ctx.status.set(AvatarStatus::Loaded),
            onerror: move |_| ctx.status.set(AvatarStatus::Error),
            ..attributes,
        }
    }
}

#[component]
pub fn Fallback(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_context::<AvatarCtx>();
    if (ctx.status)() == AvatarStatus::Loaded {
        return rsx! {};
    }
    let attrs = part_attrs(av::SCOPE, av::FALLBACK, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Badge(
    #[props(default)] presence: PresenceStatus,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let attrs = part_attrs(
        av::SCOPE,
        av::BADGE,
        AttrOptions::new().state(presence.as_str()),
    );
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
        }
    }
}
