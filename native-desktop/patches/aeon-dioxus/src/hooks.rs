//! Dioxus hooks bridging executable Aeon statecharts to reactive signals (`UI = f(snapshot)`).

use aeon_core::{LayoutMode, StateValue};
use aeon_primitives::{Snapshot, Statechart};
use core::marker::PhantomData;
use dioxus::prelude::*;

/// Reactive handle to a running [`Statechart`] inside a Dioxus component tree.
///
/// `Copy` + `PartialEq` so it can be moved freely into event closures and passed as component props.
pub struct AeonMachineHandle<M: Statechart + 'static> {
    signal: Signal<Snapshot<M::State, M::Context>>,
    _machine: PhantomData<fn() -> M>,
}

impl<M: Statechart + 'static> Clone for AeonMachineHandle<M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M: Statechart + 'static> Copy for AeonMachineHandle<M> {}

impl<M: Statechart + 'static> PartialEq for AeonMachineHandle<M> {
    fn eq(&self, other: &Self) -> bool {
        self.signal == other.signal
    }
}

impl<M: Statechart + 'static> Eq for AeonMachineHandle<M> {}

impl<M: Statechart + 'static> AeonMachineHandle<M> {
    /// Expose the underlying Dioxus signal for advanced composition.
    pub fn signal(&self) -> Signal<Snapshot<M::State, M::Context>> {
        self.signal
    }

    /// Reactively read and clone the current snapshot.
    pub fn snapshot(&self) -> Snapshot<M::State, M::Context> {
        self.signal.read().clone()
    }

    /// Non-reactively inspect the current snapshot (useful inside effect/sync logic).
    pub fn peek_snapshot(&self) -> Snapshot<M::State, M::Context> {
        self.signal.peek().clone()
    }

    /// Reactively read the active state value.
    pub fn state(&self) -> M::State {
        self.signal.read().value.clone()
    }

    /// Reactively read the machine context.
    pub fn context(&self) -> M::Context {
        self.signal.read().context.clone()
    }

    /// Reactively project the active state into an `aeon_core::StateValue` tree.
    pub fn state_value(&self) -> StateValue {
        M::state_value(&self.signal.read().value)
    }

    /// Reactively flatten the active state for `data-aeon-state`.
    pub fn state_attr(&self) -> String {
        M::state_attr(&self.signal.read().value)
    }

    /// Dispatch an event through the pure statechart transition function.
    ///
    /// Skips writing to the signal when the transition is a no-op (`next == current`)
    /// to avoid redundant downstream re-renders.
    pub fn send(&self, event: M::Event) {
        let next = {
            let current = self.signal.peek();
            let candidate = M::transition(&current, event);
            if candidate == *current {
                return;
            }
            candidate
        };
        let mut sig = self.signal;
        sig.set(next);
    }

    /// Reset the statechart to its initial snapshot for `input`.
    pub fn reset(&self, input: M::Input) {
        let mut sig = self.signal;
        sig.set(M::initial(input));
    }
}

/// Start a statechart with its default input and subscribe the current component to snapshots.
pub fn use_aeon_machine<M: Statechart + 'static>() -> AeonMachineHandle<M> {
    use_aeon_machine_with::<M>(M::Input::default())
}

/// Start a statechart with explicit initial input and subscribe the current component to snapshots.
pub fn use_aeon_machine_with<M: Statechart + 'static>(input: M::Input) -> AeonMachineHandle<M> {
    let mut initial = Some(input);
    let signal = use_signal(move || M::initial(initial.take().unwrap_or_default()));
    AeonMachineHandle {
        signal,
        _machine: PhantomData,
    }
}

/// Store a non-reactive prop (such as an `EventHandler` or config value only read in event
/// handlers) in a [`CopyValue`] updated synchronously on render — avoiding a reactive [`Signal`]
/// allocation and `use_effect` cycle.
pub fn use_prop_ref<T: 'static>(value: T) -> CopyValue<T> {
    let mut init = Some(value);
    let mut cell = use_hook(|| CopyValue::new(init.take().expect("initial prop value")));
    if let Some(next) = init {
        cell.set(next);
    }
    cell
}

/// Mirror a component prop into a `Signal<T>` via `use_effect` so context consumers always
/// observe updated props without mutating signals synchronously during render.
pub fn use_synced_prop<T: Clone + PartialEq + 'static>(value: T) -> Signal<T> {
    let mut sig = use_signal(|| value.clone());
    use_effect(use_reactive((&value,), move |(next,)| {
        if *sig.peek() != next {
            sig.set(next);
        }
    }));
    sig
}

/// Observe the active responsive [`LayoutMode`] (`wide` vs `compact`) via `matchMedia`.
///
/// Defaults to [`LayoutMode::Wide`] under SSR and updates reactively on Web/Desktop WebView
/// whenever the viewport crosses `compact_query` (default [`aeon_core::DEFAULT_COMPACT_MQ`]).
pub fn use_layout_mode(compact_query: Option<&'static str>) -> Signal<LayoutMode> {
    let mut mode = use_signal(LayoutMode::default);
    crate::dom::use_layout_mode_observer(
        compact_query.map(str::to_string),
        true,
        Callback::new(move |next| {
            if *mode.peek() != next {
                mode.set(next);
            }
        }),
    );
    mode
}
