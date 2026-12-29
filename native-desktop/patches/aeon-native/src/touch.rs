//! Closed statechart-driven touch gesture controller for mobile and touch-enabled surfaces.
//!
//! Handles tap-to-click, tap-cancel slop, drag scrolling with viscous momentum deceleration,
//! long press, multi-touch safety, and zero-wakeup idle pacing without introducing sticky hover.

use std::time::Duration;

use aeon_core::StateValue;
use aeon_primitives::{Actor, Snapshot, Statechart};

/// Tunable thresholds for [`TouchGestureMachine`] and [`TouchGestureController`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchConfig {
    /// Logical-pixel movement radius before a pending tap converts into a drag scroll.
    pub tap_slop_px: f32,
    /// Hold duration in seconds before a stationary touch emits a long press.
    pub long_press_secs: f64,
    /// Minimum release speed (logical px/s) required to enter momentum coasting.
    pub min_momentum_velocity: f32,
    /// Speed (logical px/s) below which momentum coasting stops and returns to `Idle`.
    pub stop_velocity: f32,
    /// Exponential deceleration constant (1/s) applied during momentum coasting.
    pub deceleration: f32,
    /// Maximum clamped launch velocity (logical px/s).
    pub max_velocity: f32,
}

impl Default for TouchConfig {
    fn default() -> Self {
        Self {
            tap_slop_px: 8.0,
            long_press_secs: 0.5,
            min_momentum_velocity: 45.0,
            stop_velocity: 12.0,
            deceleration: 3.8,
            max_velocity: 4500.0,
        }
    }
}

/// Closed state of the touch gesture recognizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TouchState {
    /// No active finger and no active scroll momentum.
    Idle,
    /// Primary finger is down within tap-cancel slop; awaiting tap, drag, or long press.
    Pending,
    /// Primary finger exceeded tap-cancel slop and is actively drag-scrolling.
    Dragging,
    /// Primary finger held stationary past `long_press_secs`; tap is cancelled.
    LongPressed,
    /// Finger lifted after a drag flick; coasting with exponential deceleration.
    Momentum,
}

/// Immutable context snapshot carried by [`TouchGestureMachine`].
#[derive(Debug, Clone, PartialEq)]
pub struct TouchContext {
    pub config: TouchConfig,
    pub active_finger: Option<u64>,
    pub start_x: f32,
    pub start_y: f32,
    pub start_time: f64,
    pub last_x: f32,
    pub last_y: f32,
    pub last_time: f64,
    pub velocity_x: f32,
    pub velocity_y: f32,
    /// When `true`, the touch started by catching active momentum scroll, so releasing
    /// without dragging stops the scroll without triggering an accidental tap click.
    pub caught_momentum: bool,
    pub reduced_motion: bool,
}

impl Default for TouchContext {
    fn default() -> Self {
        Self::with_config(TouchConfig::default())
    }
}

impl TouchContext {
    pub fn with_config(config: TouchConfig) -> Self {
        Self {
            config,
            active_finger: None,
            start_x: 0.0,
            start_y: 0.0,
            start_time: 0.0,
            last_x: 0.0,
            last_y: 0.0,
            last_time: 0.0,
            velocity_x: 0.0,
            velocity_y: 0.0,
            caught_momentum: false,
            reduced_motion: false,
        }
    }
}

/// Input events fed into [`TouchGestureMachine`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TouchEvent {
    Start {
        id: u64,
        x: f32,
        y: f32,
        time_secs: f64,
        reduced_motion: bool,
    },
    Move {
        id: u64,
        x: f32,
        y: f32,
        time_secs: f64,
    },
    End {
        id: u64,
        x: f32,
        y: f32,
        time_secs: f64,
        reduced_motion: bool,
    },
    Cancel {
        id: u64,
    },
    Tick {
        time_secs: f64,
        reduced_motion: bool,
    },
    /// Momentum hit a clamped scroll boundary and cannot advance further.
    HitScrollBoundary,
    /// Cancel all active gesture/momentum state (e.g. window blur or lifecycle suspend).
    Reset,
}

/// Pure actions emitted by [`TouchGestureController`] for the host runtime to execute.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TouchAction {
    /// Apply transient `:active` press feedback at `(x, y)` (never sets `:hover`).
    PressFeedback { x: f32, y: f32 },
    /// Clear transient `:active` feedback without clicking (e.g. slop cancel, long press, or cancel).
    CancelFeedback,
    /// Commit a tap at `(x, y)` (pointer down + pointer up + click, with no sticky hover).
    Tap { x: f32, y: f32 },
    /// Fire a long press at `(x, y)` (cancelling any pending tap).
    LongPress { x: f32, y: f32 },
    /// Scroll by `(dx, dy)` logical pixels at `(x, y)` using pure geometry.
    Scroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        momentum: bool,
    },
}

/// Closed deterministic statechart governing touch tap, drag scroll, long press, and momentum.
pub struct TouchGestureMachine;

fn sanitize_coord(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn sanitize_time(t: f64) -> f64 {
    if t.is_finite() && t >= 0.0 { t } else { 0.0 }
}

fn speed(vx: f32, vy: f32) -> f32 {
    (vx * vx + vy * vy).sqrt()
}

fn clamp_velocity(vx: f32, vy: f32, max_speed: f32) -> (f32, f32) {
    let s = speed(vx, vy);
    if s <= max_speed || s <= f32::EPSILON {
        (vx, vy)
    } else {
        let scale = max_speed / s;
        (vx * scale, vy * scale)
    }
}

impl Statechart for TouchGestureMachine {
    type State = TouchState;
    type Context = TouchContext;
    type Event = TouchEvent;
    type Input = TouchConfig;

    const ID: &'static str = "aeon.touch_gesture";

    fn initial(input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(TouchState::Idle, TouchContext::with_config(input))
    }

    fn transition(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> Snapshot<Self::State, Self::Context> {
        let mut ctx = snapshot.context.clone();
        match (snapshot.value, event) {
            (_, TouchEvent::Reset) | (TouchState::Momentum, TouchEvent::HitScrollBoundary) => {
                ctx.active_finger = None;
                ctx.velocity_x = 0.0;
                ctx.velocity_y = 0.0;
                ctx.caught_momentum = false;
                Snapshot::new(TouchState::Idle, ctx)
            }
            (TouchState::Idle | TouchState::Momentum, TouchEvent::Start { id, x, y, time_secs, reduced_motion }) => {
                let x = sanitize_coord(x);
                let y = sanitize_coord(y);
                let t = sanitize_time(time_secs);
                let caught = snapshot.value == TouchState::Momentum
                    && speed(ctx.velocity_x, ctx.velocity_y) >= ctx.config.min_momentum_velocity;
                ctx.active_finger = Some(id);
                ctx.start_x = x;
                ctx.start_y = y;
                ctx.start_time = t;
                ctx.last_x = x;
                ctx.last_y = y;
                ctx.last_time = t;
                ctx.velocity_x = 0.0;
                ctx.velocity_y = 0.0;
                ctx.caught_momentum = caught;
                ctx.reduced_motion = reduced_motion;
                Snapshot::new(TouchState::Pending, ctx)
            }
            // Secondary finger arrives while a primary tap is pending: cancel tap-click safety.
            (TouchState::Pending, TouchEvent::Start { id, .. }) if ctx.active_finger != Some(id) => {
                ctx.caught_momentum = true;
                Snapshot::new(TouchState::Pending, ctx)
            }
            (TouchState::Pending, TouchEvent::Move { id, x, y, time_secs })
                if ctx.active_finger == Some(id) =>
            {
                let x = sanitize_coord(x);
                let y = sanitize_coord(y);
                let t = sanitize_time(time_secs);
                let dist = ((x - ctx.start_x).powi(2) + (y - ctx.start_y).powi(2)).sqrt();
                if dist >= ctx.config.tap_slop_px.max(1.0) {
                    let dt = (t - ctx.last_time).clamp(0.001, 0.25) as f32;
                    let (vx, vy) = clamp_velocity(
                        (x - ctx.last_x) / dt,
                        (y - ctx.last_y) / dt,
                        ctx.config.max_velocity,
                    );
                    ctx.last_x = x;
                    ctx.last_y = y;
                    ctx.last_time = t;
                    ctx.velocity_x = vx;
                    ctx.velocity_y = vy;
                    ctx.caught_momentum = false;
                    Snapshot::new(TouchState::Dragging, ctx)
                } else {
                    Snapshot::new(TouchState::Pending, ctx)
                }
            }
            (TouchState::Dragging, TouchEvent::Move { id, x, y, time_secs })
                if ctx.active_finger == Some(id) =>
            {
                let x = sanitize_coord(x);
                let y = sanitize_coord(y);
                let t = sanitize_time(time_secs);
                let dt = (t - ctx.last_time) as f32;
                if dt > 0.0005 {
                    let clamped_dt = dt.clamp(0.001, 0.25);
                    let inst_vx = (x - ctx.last_x) / clamped_dt;
                    let inst_vy = (y - ctx.last_y) / clamped_dt;
                    // Smooth instantaneous velocity with EMA to avoid jitter spikes.
                    let alpha = (clamped_dt / 0.04).clamp(0.25, 0.85);
                    let next_vx = ctx.velocity_x * (1.0 - alpha) + inst_vx * alpha;
                    let next_vy = ctx.velocity_y * (1.0 - alpha) + inst_vy * alpha;
                    let (vx, vy) = clamp_velocity(next_vx, next_vy, ctx.config.max_velocity);
                    ctx.velocity_x = vx;
                    ctx.velocity_y = vy;
                }
                ctx.last_x = x;
                ctx.last_y = y;
                ctx.last_time = t;
                Snapshot::new(TouchState::Dragging, ctx)
            }
            (TouchState::Pending, TouchEvent::Tick { time_secs, .. }) => {
                let t = sanitize_time(time_secs);
                if t - ctx.start_time >= ctx.config.long_press_secs.max(0.05) {
                    ctx.last_time = t;
                    ctx.caught_momentum = false;
                    Snapshot::new(TouchState::LongPressed, ctx)
                } else {
                    Snapshot::new(TouchState::Pending, ctx)
                }
            }
            (TouchState::Pending, TouchEvent::End { id, .. })
                if ctx.active_finger == Some(id) =>
            {
                ctx.active_finger = None;
                ctx.velocity_x = 0.0;
                ctx.velocity_y = 0.0;
                ctx.caught_momentum = false;
                Snapshot::new(TouchState::Idle, ctx)
            }
            (TouchState::Dragging, TouchEvent::End { id, x, y, time_secs, reduced_motion })
                if ctx.active_finger == Some(id) =>
            {
                let x = sanitize_coord(x);
                let y = sanitize_coord(y);
                let t = sanitize_time(time_secs);
                let idle_gap = (t - ctx.last_time).max(0.0);
                ctx.active_finger = None;
                ctx.last_x = x;
                ctx.last_y = y;
                ctx.last_time = t;
                ctx.reduced_motion = reduced_motion;
                // If the finger paused > 120ms before lifting, do not launch momentum.
                let stale = idle_gap > 0.12;
                if !reduced_motion
                    && !stale
                    && speed(ctx.velocity_x, ctx.velocity_y) >= ctx.config.min_momentum_velocity
                {
                    Snapshot::new(TouchState::Momentum, ctx)
                } else {
                    ctx.velocity_x = 0.0;
                    ctx.velocity_y = 0.0;
                    Snapshot::new(TouchState::Idle, ctx)
                }
            }
            (TouchState::LongPressed, TouchEvent::End { id, .. })
                if ctx.active_finger == Some(id) =>
            {
                ctx.active_finger = None;
                ctx.velocity_x = 0.0;
                ctx.velocity_y = 0.0;
                ctx.caught_momentum = false;
                Snapshot::new(TouchState::Idle, ctx)
            }
            (TouchState::Pending | TouchState::Dragging | TouchState::LongPressed, TouchEvent::Cancel { id })
                if ctx.active_finger == Some(id) =>
            {
                ctx.active_finger = None;
                ctx.velocity_x = 0.0;
                ctx.velocity_y = 0.0;
                ctx.caught_momentum = false;
                Snapshot::new(TouchState::Idle, ctx)
            }
            (TouchState::Momentum, TouchEvent::Tick { time_secs, reduced_motion }) => {
                let t = sanitize_time(time_secs);
                if reduced_motion {
                    ctx.velocity_x = 0.0;
                    ctx.velocity_y = 0.0;
                    ctx.last_time = t;
                    return Snapshot::new(TouchState::Idle, ctx);
                }
                let dt = (t - ctx.last_time).clamp(0.0, 0.1) as f32;
                ctx.last_time = t;
                if dt <= 0.0 {
                    return Snapshot::new(TouchState::Momentum, ctx);
                }
                let decay = (-ctx.config.deceleration.max(0.1) * dt).exp();
                ctx.velocity_x *= decay;
                ctx.velocity_y *= decay;
                if speed(ctx.velocity_x, ctx.velocity_y) < ctx.config.stop_velocity.max(1.0) {
                    ctx.velocity_x = 0.0;
                    ctx.velocity_y = 0.0;
                    Snapshot::new(TouchState::Idle, ctx)
                } else {
                    Snapshot::new(TouchState::Momentum, ctx)
                }
            }
            _ => snapshot.clone(),
        }
    }

    fn state_value(state: &Self::State) -> StateValue {
        StateValue::Leaf(match state {
            TouchState::Idle => "idle",
            TouchState::Pending => "pending",
            TouchState::Dragging => "dragging",
            TouchState::LongPressed => "long-pressed",
            TouchState::Momentum => "momentum",
        })
    }
}

/// Stateful touch controller wrapping `Actor<TouchGestureMachine>` and producing
/// pure [`TouchAction`] commands for the native runtime.
#[derive(Debug, Clone)]
pub struct TouchGestureController {
    actor: Actor<TouchGestureMachine>,
}

impl Default for TouchGestureController {
    fn default() -> Self {
        Self::new(TouchConfig::default())
    }
}

impl TouchGestureController {
    pub fn new(config: TouchConfig) -> Self {
        Self {
            actor: Actor::new(config),
        }
    }

    pub fn config(&self) -> TouchConfig {
        self.actor.context().config
    }

    pub fn set_config(&mut self, config: TouchConfig) {
        self.actor.reset(config);
    }

    pub fn state(&self) -> TouchState {
        *self.actor.state()
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.state(), TouchState::Idle)
    }

    /// Returns the next wake delay needed for long-press detection or momentum coasting,
    /// or `None` when idle/dragging/long-pressed (zero idle CPU wakeups).
    pub fn next_wake_delay(&self, now_secs: f64) -> Option<Duration> {
        match self.state() {
            TouchState::Pending => {
                let deadline =
                    self.actor.context().start_time + self.actor.context().config.long_press_secs;
                let rem = (deadline - sanitize_time(now_secs)).max(0.0);
                Some(Duration::from_secs_f64(rem))
            }
            TouchState::Momentum => Some(Duration::from_millis(8)),
            TouchState::Idle | TouchState::Dragging | TouchState::LongPressed => None,
        }
    }

    /// Process a touch start (`TouchPhase::Started`).
    pub fn touch_start(
        &mut self,
        id: u64,
        x: f32,
        y: f32,
        time_secs: f64,
        reduced_motion: bool,
    ) -> Vec<TouchAction> {
        let prev = self.state();
        self.actor.send(TouchEvent::Start {
            id,
            x,
            y,
            time_secs,
            reduced_motion,
        });
        let next = self.state();
        if matches!(prev, TouchState::Idle | TouchState::Momentum) && next == TouchState::Pending {
            if self.actor.context().caught_momentum {
                vec![TouchAction::CancelFeedback]
            } else {
                vec![TouchAction::PressFeedback {
                    x: sanitize_coord(x),
                    y: sanitize_coord(y),
                }]
            }
        } else if prev == TouchState::Pending && self.actor.context().caught_momentum {
            vec![TouchAction::CancelFeedback]
        } else {
            Vec::new()
        }
    }

    /// Process a touch move (`TouchPhase::Moved`).
    pub fn touch_move(
        &mut self,
        id: u64,
        x: f32,
        y: f32,
        time_secs: f64,
    ) -> Vec<TouchAction> {
        let prev = self.state();
        let prev_x = self.actor.context().last_x;
        let prev_y = self.actor.context().last_y;
        let active_id = self.actor.context().active_finger;
        if active_id != Some(id) {
            return Vec::new();
        }
        self.actor.send(TouchEvent::Move {
            id,
            x,
            y,
            time_secs,
        });
        let next = self.state();
        let cur_x = self.actor.context().last_x;
        let cur_y = self.actor.context().last_y;
        let anchor_x = self.actor.context().start_x;
        let anchor_y = self.actor.context().start_y;
        let mut actions = Vec::new();
        if prev == TouchState::Pending && next == TouchState::Dragging {
            actions.push(TouchAction::CancelFeedback);
            let dx = cur_x - prev_x;
            let dy = cur_y - prev_y;
            if dx.abs() > f32::EPSILON || dy.abs() > f32::EPSILON {
                actions.push(TouchAction::Scroll {
                    x: anchor_x,
                    y: anchor_y,
                    dx,
                    dy,
                    momentum: false,
                });
            }
        } else if prev == TouchState::Dragging && next == TouchState::Dragging {
            let dx = cur_x - prev_x;
            let dy = cur_y - prev_y;
            if dx.abs() > f32::EPSILON || dy.abs() > f32::EPSILON {
                actions.push(TouchAction::Scroll {
                    x: anchor_x,
                    y: anchor_y,
                    dx,
                    dy,
                    momentum: false,
                });
            }
        }
        actions
    }

    /// Process a touch release (`TouchPhase::Ended`).
    pub fn touch_end(
        &mut self,
        id: u64,
        x: f32,
        y: f32,
        time_secs: f64,
        reduced_motion: bool,
    ) -> Vec<TouchAction> {
        let prev = self.state();
        let active_id = self.actor.context().active_finger;
        if active_id != Some(id) {
            return Vec::new();
        }
        let was_caught = self.actor.context().caught_momentum;
        self.actor.send(TouchEvent::End {
            id,
            x,
            y,
            time_secs,
            reduced_motion,
        });
        match prev {
            TouchState::Pending => {
                if was_caught {
                    vec![TouchAction::CancelFeedback]
                } else {
                    vec![TouchAction::Tap {
                        x: sanitize_coord(x),
                        y: sanitize_coord(y),
                    }]
                }
            }
            TouchState::LongPressed | TouchState::Dragging => vec![TouchAction::CancelFeedback],
            _ => Vec::new(),
        }
    }

    /// Process a touch cancel (`TouchPhase::Cancelled`).
    pub fn touch_cancel(&mut self, id: u64) -> Vec<TouchAction> {
        let prev = self.state();
        if self.actor.context().active_finger != Some(id) {
            return Vec::new();
        }
        self.actor.send(TouchEvent::Cancel { id });
        if prev != TouchState::Idle {
            vec![TouchAction::CancelFeedback]
        } else {
            Vec::new()
        }
    }

    /// Advance time for long-press detection and momentum coasting.
    pub fn tick(&mut self, time_secs: f64, reduced_motion: bool) -> Vec<TouchAction> {
        let prev = self.state();
        let prev_time = self.actor.context().last_time;
        let prev_vx = self.actor.context().velocity_x;
        let prev_vy = self.actor.context().velocity_y;
        let start_x = self.actor.context().start_x;
        let start_y = self.actor.context().start_y;

        self.actor.send(TouchEvent::Tick {
            time_secs,
            reduced_motion,
        });
        let next = self.state();

        match (prev, next) {
            (TouchState::Pending, TouchState::LongPressed) => vec![
                TouchAction::CancelFeedback,
                TouchAction::LongPress {
                    x: start_x,
                    y: start_y,
                },
            ],
            (TouchState::Momentum, TouchState::Momentum) => {
                let dt = (sanitize_time(time_secs) - prev_time).clamp(0.0, 0.1) as f32;
                if dt <= 0.0 {
                    return Vec::new();
                }
                let cur_vx = self.actor.context().velocity_x;
                let cur_vy = self.actor.context().velocity_y;
                // Trapezoidal displacement over the step.
                let dx = 0.5 * (prev_vx + cur_vx) * dt;
                let dy = 0.5 * (prev_vy + cur_vy) * dt;
                if dx.abs() > f32::EPSILON || dy.abs() > f32::EPSILON {
                    vec![TouchAction::Scroll {
                        x: start_x,
                        y: start_y,
                        dx,
                        dy,
                        momentum: true,
                    }]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// Notify the controller that a momentum scroll step hit the container's boundary.
    pub fn notify_scroll_boundary(&mut self) {
        if self.state() == TouchState::Momentum {
            self.actor.send(TouchEvent::HitScrollBoundary);
        }
    }

    /// Hard-reset all gesture and momentum state (e.g. on blur or lifecycle suspend).
    pub fn reset(&mut self) -> Vec<TouchAction> {
        let was_active = self.is_active();
        self.actor.send(TouchEvent::Reset);
        if was_active {
            vec![TouchAction::CancelFeedback]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_within_slop_commits_tap_and_returns_idle() {
        let mut ctrl = TouchGestureController::default();
        assert_eq!(ctrl.state(), TouchState::Idle);
        let start = ctrl.touch_start(1, 100.0, 200.0, 1.0, false);
        assert_eq!(start, vec![TouchAction::PressFeedback { x: 100.0, y: 200.0 }]);
        assert_eq!(ctrl.state(), TouchState::Pending);

        // Jitter below tap_slop_px stays Pending.
        assert!(ctrl.touch_move(1, 103.0, 204.0, 1.05).is_empty());
        assert_eq!(ctrl.state(), TouchState::Pending);

        let end = ctrl.touch_end(1, 103.0, 204.0, 1.08, false);
        assert_eq!(end, vec![TouchAction::Tap { x: 103.0, y: 204.0 }]);
        assert_eq!(ctrl.state(), TouchState::Idle);
        assert!(ctrl.next_wake_delay(1.08).is_none());
    }

    #[test]
    fn drag_exceeding_slop_cancels_tap_scrolls_and_coasts_with_momentum() {
        let mut ctrl = TouchGestureController::default();
        ctrl.touch_start(1, 50.0, 300.0, 0.0, false);

        // Move 20px upward -> exceeds 8px slop -> Dragging + CancelFeedback + Scroll.
        let m1 = ctrl.touch_move(1, 50.0, 280.0, 0.016);
        assert_eq!(ctrl.state(), TouchState::Dragging);
        assert_eq!(m1[0], TouchAction::CancelFeedback);
        assert!(matches!(m1[1], TouchAction::Scroll { dy, momentum: false, .. } if (dy + 20.0).abs() < 0.01));

        let m2 = ctrl.touch_move(1, 50.0, 240.0, 0.032);
        assert!(matches!(m2[0], TouchAction::Scroll { dy, momentum: false, .. } if (dy + 40.0).abs() < 0.01));

        // Lift quickly -> enters Momentum, never emits Tap.
        let end = ctrl.touch_end(1, 50.0, 240.0, 0.040, false);
        assert_eq!(end, vec![TouchAction::CancelFeedback]);
        assert_eq!(ctrl.state(), TouchState::Momentum);
        assert!(ctrl.next_wake_delay(0.040).is_some());

        // Coast over several ticks until velocity decays to Idle.
        let mut total_momentum_dy = 0.0f32;
        let mut t = 0.040;
        for _ in 0..200 {
            t += 0.016;
            for act in ctrl.tick(t, false) {
                if let TouchAction::Scroll { dy, momentum: true, .. } = act {
                    total_momentum_dy += dy;
                }
            }
            if ctrl.state() == TouchState::Idle {
                break;
            }
        }
        assert_eq!(ctrl.state(), TouchState::Idle);
        assert!(total_momentum_dy < -100.0, "expected negative momentum scroll, got {total_momentum_dy}");
        assert!(ctrl.next_wake_delay(t).is_none());
    }

    #[test]
    fn catching_momentum_stops_scroll_without_accidental_tap_click() {
        let mut ctrl = TouchGestureController::default();
        ctrl.touch_start(1, 50.0, 300.0, 0.0, false);
        ctrl.touch_move(1, 50.0, 250.0, 0.016);
        ctrl.touch_end(1, 50.0, 250.0, 0.020, false);
        assert_eq!(ctrl.state(), TouchState::Momentum);

        // Second touch catches the fast scroll and lifts immediately.
        let s2 = ctrl.touch_start(2, 50.0, 250.0, 0.050, false);
        assert_eq!(s2, vec![TouchAction::CancelFeedback]);
        let e2 = ctrl.touch_end(2, 50.0, 250.0, 0.080, false);
        assert_eq!(e2, vec![TouchAction::CancelFeedback]);
        assert_eq!(ctrl.state(), TouchState::Idle);
    }

    #[test]
    fn long_press_fires_after_threshold_and_suppresses_tap() {
        let mut ctrl = TouchGestureController::default();
        ctrl.touch_start(1, 80.0, 120.0, 2.0, false);
        assert!(ctrl.tick(2.4, false).is_empty());
        assert_eq!(ctrl.state(), TouchState::Pending);

        let lp = ctrl.tick(2.55, false);
        assert_eq!(ctrl.state(), TouchState::LongPressed);
        assert_eq!(
            lp,
            vec![
                TouchAction::CancelFeedback,
                TouchAction::LongPress { x: 80.0, y: 120.0 }
            ]
        );
        let end = ctrl.touch_end(1, 80.0, 120.0, 2.7, false);
        assert_eq!(end, vec![TouchAction::CancelFeedback]);
        assert_eq!(ctrl.state(), TouchState::Idle);
    }

    #[test]
    fn reduced_motion_suppresses_momentum() {
        let mut ctrl = TouchGestureController::default();
        ctrl.touch_start(1, 10.0, 300.0, 0.0, true);
        ctrl.touch_move(1, 10.0, 220.0, 0.016);
        ctrl.touch_end(1, 10.0, 220.0, 0.020, true);
        assert_eq!(ctrl.state(), TouchState::Idle);
    }
}
