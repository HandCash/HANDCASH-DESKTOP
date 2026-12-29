//! Headless RangeSlider compound component driven by [`RangeSliderMachine`].
//!
//! Supports keyboard stepping (`Arrow*`/`Home`/`End`), nearest-thumb track click seeking,
//! and smooth window-level pointer dragging.

use aeon_core::{anatomy::range_slider as rsl, part_attrs, AttrOptions};
use aeon_primitives::{
    RangeSliderContext, RangeSliderEvent, RangeSliderMachine, RangeSliderState, RangeThumb,
};
use dioxus::prelude::*;
use std::rc::Rc;

use crate::dom::{
    nearest_range_thumb, next_uid, slider_value_from_client_x, use_window_pointer_drag,
};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct RangeSliderHandle {
    machine: AeonMachineHandle<RangeSliderMachine>,
    on_values_change: CopyValue<Option<EventHandler<[f64; 2]>>>,
    track_node: Signal<Option<Rc<MountedData>>>,
    track_bounds: Signal<Option<(f64, f64)>>,
}

impl RangeSliderHandle {
    pub fn state(&self) -> RangeSliderState {
        self.machine.state()
    }

    pub fn context(&self) -> RangeSliderContext {
        self.machine.context()
    }

    pub fn values(&self) -> [f64; 2] {
        self.machine.context().values
    }

    pub fn percents(&self) -> [f64; 2] {
        self.machine.context().percents()
    }

    pub fn send(&self, event: RangeSliderEvent) {
        let prev = self.machine.peek_snapshot().context.values;
        self.machine.send(event);
        let next = self.machine.peek_snapshot().context.values;
        if (next[0] - prev[0]).abs() > f64::EPSILON || (next[1] - prev[1]).abs() > f64::EPSILON {
            if let Some(cb) = (self.on_values_change)() {
                cb.call(next);
            }
        }
    }

    fn apply_client_x(&self, client_x: f64) {
        if let Some((left, width)) = *self.track_bounds.peek() {
            let c = self.machine.peek_snapshot().context;
            let next = slider_value_from_client_x(client_x, left, width, c.min, c.max);
            self.send(RangeSliderEvent::PointerMove(next));
        }
    }

    fn start_thumb_drag(&self, thumb: RangeThumb) {
        if self.machine.peek_snapshot().context.disabled {
            return;
        }
        self.send(RangeSliderEvent::PointerDown(thumb));
        let handle = *self;
        if let Some(node) = self.track_node.peek().clone() {
            spawn(async move {
                if let Ok(rect) = node.get_client_rect().await {
                    let mut bounds = handle.track_bounds;
                    bounds.set(Some((rect.origin.x, rect.size.width)));
                }
            });
        }
    }

    fn start_track_drag(&self, client_x: f64) {
        if self.machine.peek_snapshot().context.disabled {
            return;
        }
        let handle = *self;
        if let Some(node) = self.track_node.peek().clone() {
            spawn(async move {
                if let Ok(rect) = node.get_client_rect().await {
                    let left = rect.origin.x;
                    let width = rect.size.width;
                    let mut bounds = handle.track_bounds;
                    bounds.set(Some((left, width)));
                    let c = handle.machine.peek_snapshot().context;
                    let val = slider_value_from_client_x(client_x, left, width, c.min, c.max);
                    let thumb = nearest_range_thumb(val, c.values);
                    handle.send(RangeSliderEvent::PointerDown(thumb));
                    handle.send(RangeSliderEvent::PointerMove(val));
                }
            });
        }
    }
}

pub fn use_range_slider_context() -> RangeSliderHandle {
    use_context::<RangeSliderHandle>()
}

#[component]
pub fn Root(
    #[props(default)] values: Option<[f64; 2]>,
    #[props(default = [20.0, 80.0])] default_values: [f64; 2],
    #[props(default = 0.0)] min: f64,
    #[props(default = 100.0)] max: f64,
    #[props(default = 1.0)] step: f64,
    #[props(default = 0)] min_steps_between: u32,
    #[props(default)] disabled: bool,
    #[props(default)] on_values_change: Option<EventHandler<[f64; 2]>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let machine = use_aeon_machine_with::<RangeSliderMachine>(RangeSliderContext {
        values: values.unwrap_or(default_values),
        min,
        max,
        step,
        min_steps_between,
        disabled,
        active_thumb: None,
    });
    let on_change_ref = use_prop_ref(on_values_change);
    let track_node = use_signal(|| None::<Rc<MountedData>>);
    let track_bounds = use_signal(|| None::<(f64, f64)>);

    use_effect(use_reactive(
        (&values, &min, &max, &step, &min_steps_between, &disabled),
        move |(values, min, max, step, min_steps_between, disabled)| {
            let snap = machine.peek_snapshot();
            if (snap.context.min - min).abs() > f64::EPSILON
                || (snap.context.max - max).abs() > f64::EPSILON
                || (snap.context.step - step).abs() > f64::EPSILON
                || snap.context.min_steps_between != min_steps_between
            {
                machine.send(RangeSliderEvent::SetBounds {
                    min,
                    max,
                    step,
                    min_steps_between,
                });
            }
            if snap.context.disabled != disabled {
                machine.send(RangeSliderEvent::SetDisabled(disabled));
            }
            if let Some(v) = values {
                let cur = machine.peek_snapshot().context.values;
                if (cur[0] - v[0]).abs() > f64::EPSILON || (cur[1] - v[1]).abs() > f64::EPSILON {
                    machine.send(RangeSliderEvent::SetValues(v));
                }
            }
        },
    ));

    let ctx = use_context_provider(|| RangeSliderHandle {
        machine,
        on_values_change: on_change_ref,
        track_node,
        track_bounds,
    });

    let drag_id = use_hook(|| next_uid("range-slider"));
    let dragging = matches!(ctx.state(), RangeSliderState::Dragging);
    use_window_pointer_drag(
        drag_id,
        dragging,
        Callback::new(move |client_x| ctx.apply_client_x(client_x)),
        Callback::new(move |_| ctx.send(RangeSliderEvent::PointerUp)),
    );

    let attrs = part_attrs(
        rsl::SCOPE,
        rsl::ROOT,
        AttrOptions::new()
            .state(ctx.machine.state_attr())
            .disabled(disabled),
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
    let ctx = use_range_slider_context();
    let attrs = part_attrs(
        rsl::SCOPE,
        rsl::TRACK,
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
                ctx.start_track_drag(evt.client_coordinates().x);
            },
            onpointermove: move |evt: PointerEvent| {
                if matches!(ctx.state(), RangeSliderState::Dragging) {
                    ctx.apply_client_x(evt.client_coordinates().x);
                }
            },
            onpointerup: move |_| ctx.send(RangeSliderEvent::PointerUp),
            onpointercancel: move |_| ctx.send(RangeSliderEvent::PointerUp),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Range(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let ctx = use_range_slider_context();
    let [start, end] = ctx.percents();
    let width = (end - start).max(0.0);
    let attrs = part_attrs(rsl::SCOPE, rsl::RANGE, AttrOptions::new());
    rsx! {
        div {
            style: "--aeon-range-start: {start}%; --aeon-range-size: {width}%;",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
        }
    }
}

#[component]
pub fn Thumb(
    thumb: RangeThumb,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let ctx = use_range_slider_context();
    let c = ctx.context();
    let idx = thumb as usize;
    let pct = c.percents()[idx];
    let val = c.values[idx];
    let active = c.active_thumb == Some(thumb);
    let attrs = part_attrs(
        rsl::SCOPE,
        rsl::THUMB,
        AttrOptions::new()
            .state(if active { "dragging" } else { "idle" })
            .disabled(c.disabled),
    );

    rsx! {
        div {
            role: "slider",
            tabindex: if c.disabled { "-1" } else { "0" },
            aria_valuemin: "{c.min}",
            aria_valuemax: "{c.max}",
            aria_valuenow: "{val}",
            style: "--aeon-range-value: {pct}%;",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            onpointerdown: move |evt: PointerEvent| {
                evt.stop_propagation();
                ctx.start_thumb_drag(thumb);
            },
            onpointerup: move |_| ctx.send(RangeSliderEvent::PointerUp),
            onkeydown: move |evt: KeyboardEvent| {
                let step = ctx.context().step;
                match evt.key() {
                    Key::ArrowRight | Key::ArrowUp => {
                        evt.prevent_default();
                        ctx.send(RangeSliderEvent::Step { thumb, delta: step });
                    }
                    Key::ArrowLeft | Key::ArrowDown => {
                        evt.prevent_default();
                        ctx.send(RangeSliderEvent::Step { thumb, delta: -step });
                    }
                    Key::Home => {
                        evt.prevent_default();
                        ctx.send(RangeSliderEvent::Home(thumb));
                    }
                    Key::End => {
                        evt.prevent_default();
                        ctx.send(RangeSliderEvent::End(thumb));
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
    let ctx = use_range_slider_context();
    let [start, end] = ctx.values();
    let attrs = part_attrs(rsl::SCOPE, rsl::VALUE_TEXT, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            "{start} – {end}"
        }
    }
}
