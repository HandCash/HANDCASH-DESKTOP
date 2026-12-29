//! Headless Slider compound component driven by [`SliderMachine`].
//!
//! Supports keyboard stepping (`Arrow*`/`Home`/`End`), track click seeking, and smooth
//! window-level pointer dragging via `MountedData::get_client_rect` + `dom::use_window_pointer_drag`.

use aeon_core::{anatomy::slider as sl, part_attrs, AttrOptions};
use aeon_primitives::{SliderContext, SliderEvent, SliderMachine, SliderState};
use dioxus::prelude::*;
use std::rc::Rc;

use crate::dom::{next_uid, slider_value_from_client_x, use_window_pointer_drag};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct SliderHandle {
    machine: AeonMachineHandle<SliderMachine>,
    on_value_change: CopyValue<Option<EventHandler<f64>>>,
    track_node: Signal<Option<Rc<MountedData>>>,
    track_bounds: Signal<Option<(f64, f64)>>,
}

impl SliderHandle {
    pub fn state(&self) -> SliderState {
        self.machine.state()
    }

    pub fn context(&self) -> SliderContext {
        self.machine.context()
    }

    pub fn value(&self) -> f64 {
        self.machine.context().value
    }

    pub fn percent(&self) -> f64 {
        self.machine.context().percent()
    }

    pub fn send(&self, event: SliderEvent) {
        let prev = self.machine.peek_snapshot().context.value;
        self.machine.send(event);
        let next = self.machine.peek_snapshot().context.value;
        if (next - prev).abs() > f64::EPSILON {
            if let Some(cb) = (self.on_value_change)() {
                cb.call(next);
            }
        }
    }

    fn apply_client_x(&self, client_x: f64) {
        if let Some((left, width)) = *self.track_bounds.peek() {
            let c = self.machine.peek_snapshot().context;
            let next = slider_value_from_client_x(client_x, left, width, c.min, c.max);
            self.send(SliderEvent::SetValue(next));
        }
    }

    fn start_pointer_drag(&self, client_x: f64, seek_immediately: bool) {
        if self.machine.peek_snapshot().context.disabled {
            return;
        }
        self.send(SliderEvent::PointerDown);
        let handle = *self;
        let mounted = self.track_node.peek().clone();
        if let Some(node) = mounted {
            spawn(async move {
                if let Ok(rect) = node.get_client_rect().await {
                    let left = rect.origin.x;
                    let width = rect.size.width;
                    let mut bounds = handle.track_bounds;
                    bounds.set(Some((left, width)));
                    if seek_immediately {
                        handle.apply_client_x(client_x);
                    }
                }
            });
        } else if seek_immediately {
            self.apply_client_x(client_x);
        }
    }
}

pub fn use_slider_context() -> SliderHandle {
    use_context::<SliderHandle>()
}

#[component]
pub fn Root(
    #[props(default)] value: Option<f64>,
    #[props(default = 0.0)] default_value: f64,
    #[props(default = 0.0)] min: f64,
    #[props(default = 100.0)] max: f64,
    #[props(default = 1.0)] step: f64,
    #[props(default)] disabled: bool,
    #[props(default)] on_value_change: Option<EventHandler<f64>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let machine = use_aeon_machine_with::<SliderMachine>(SliderContext {
        value: value.unwrap_or(default_value),
        min,
        max,
        step,
        disabled,
    });
    let on_change_ref = use_prop_ref(on_value_change);
    let track_node = use_signal(|| None::<Rc<MountedData>>);
    let track_bounds = use_signal(|| None::<(f64, f64)>);

    use_effect(use_reactive(
        (&value, &min, &max, &step, &disabled),
        move |(value, min, max, step, disabled)| {
            let snap = machine.peek_snapshot();
            if (snap.context.min - min).abs() > f64::EPSILON
                || (snap.context.max - max).abs() > f64::EPSILON
                || (snap.context.step - step).abs() > f64::EPSILON
            {
                machine.send(SliderEvent::SetBounds { min, max, step });
            }
            if snap.context.disabled != disabled {
                machine.send(SliderEvent::SetDisabled(disabled));
            }
            if let Some(v) = value {
                if (machine.peek_snapshot().context.value - v).abs() > f64::EPSILON {
                    machine.send(SliderEvent::SetValue(v));
                }
            }
        },
    ));

    let ctx = use_context_provider(|| SliderHandle {
        machine,
        on_value_change: on_change_ref,
        track_node,
        track_bounds,
    });

    let drag_id = use_hook(|| next_uid("slider"));
    let dragging = ctx.state().is_dragging();
    use_window_pointer_drag(
        drag_id,
        dragging,
        Callback::new(move |client_x| ctx.apply_client_x(client_x)),
        Callback::new(move |_| ctx.send(SliderEvent::PointerUp)),
    );

    let state_str = ctx.machine.state_attr();
    let attrs = part_attrs(
        sl::SCOPE,
        sl::ROOT,
        AttrOptions::new().state(state_str).disabled(disabled),
    );

    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Track(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_slider_context();
    let attrs = part_attrs(
        sl::SCOPE,
        sl::TRACK,
        AttrOptions::new().state(ctx.state().as_str()),
    );
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onmounted: move |evt: MountedEvent| {
                let mut node = ctx.track_node;
                node.set(Some(evt.data()));
            },
            onpointerdown: move |evt: PointerEvent| {
                let x = evt.client_coordinates().x;
                ctx.start_pointer_drag(x, true);
            },
            onpointermove: move |evt: PointerEvent| {
                if ctx.state().is_dragging() {
                    ctx.apply_client_x(evt.client_coordinates().x);
                }
            },
            onpointerup: move |_| ctx.send(SliderEvent::PointerUp),
            onpointercancel: move |_| ctx.send(SliderEvent::PointerUp),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Range(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let ctx = use_slider_context();
    let pct = ctx.percent();
    let attrs = part_attrs(sl::SCOPE, sl::RANGE, AttrOptions::new());
    rsx! {
        div {
            style: "--aeon-slider-value: {pct}%;",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
        }
    }
}

#[component]
pub fn Thumb(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let ctx = use_slider_context();
    let c = ctx.context();
    let pct = c.percent();
    let attrs = part_attrs(
        sl::SCOPE,
        sl::THUMB,
        AttrOptions::new()
            .state(ctx.state().as_str())
            .disabled(c.disabled),
    );

    rsx! {
        div {
            role: "slider",
            tabindex: if c.disabled { "-1" } else { "0" },
            aria_valuemin: "{c.min}",
            aria_valuemax: "{c.max}",
            aria_valuenow: "{c.value}",
            style: "--aeon-slider-value: {pct}%;",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            onpointerdown: move |evt: PointerEvent| {
                evt.stop_propagation();
                ctx.start_pointer_drag(evt.client_coordinates().x, false);
            },
            onpointerup: move |_| ctx.send(SliderEvent::PointerUp),
            onkeydown: move |evt: KeyboardEvent| {
                let step = ctx.context().step;
                match evt.key() {
                    Key::ArrowRight | Key::ArrowUp => {
                        evt.prevent_default();
                        ctx.send(SliderEvent::Step(step));
                    }
                    Key::ArrowLeft | Key::ArrowDown => {
                        evt.prevent_default();
                        ctx.send(SliderEvent::Step(-step));
                    }
                    Key::Home => {
                        evt.prevent_default();
                        ctx.send(SliderEvent::Home);
                    }
                    Key::End => {
                        evt.prevent_default();
                        ctx.send(SliderEvent::End);
                    }
                    _ => {}
                }
            },
            ..attributes,
        }
    }
}

#[component]
pub fn ValueText(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let ctx = use_slider_context();
    let val = ctx.value();
    let attrs = part_attrs(sl::SCOPE, sl::VALUE_TEXT, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            "{val}"
        }
    }
}
