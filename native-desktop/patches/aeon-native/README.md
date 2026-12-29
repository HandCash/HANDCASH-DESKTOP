# Aeon UI

**Framework-free, statechart-driven UI in pure Rust — clear for humans, precise for agents.**

**State is defined first. UI represents the totality of that definition.**

> **Coding agents:** read **[AGENTS.md](./AGENTS.md)** first, then [docs/CONTRACTS.md](./docs/CONTRACTS.md), [docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md), and [docs/MACHINES.md](./docs/MACHINES.md).
>
> *Looking for the legacy TypeScript/React/Panda engine?* It is archived at git tag `v1.11.0`. Active development is 100% pure Rust (zero Node/TypeScript build steps).

Aeon UI models interactive behavior as zero-dependency closed Rust statecharts (`aeon-primitives`), projects every snapshot deterministically onto `data-aeon-scope`, `data-aeon-part`, and `data-aeon-state` contracts (`aeon-core`), styles them with pure CSS keyed strictly on `[data-aeon-*]` and typed design tokens (`aeon-ui`), and renders directly to native desktop (`aeon-native`), Dioxus (`aeon-dioxus`), and browser/SSR (`aeon-web`).

## Which crate should I use?

| Goal | Recommended crate(s) | Features |
|------|----------------------|----------|
| Headless statecharts + `data-aeon-*` contracts only | `aeon-core`, `aeon-primitives` | default (zero external deps) |
| Pure `[data-aeon-*]` CSS themes + tokens (framework-free) | `aeon-ui` | default (`[]`, zero framework deps) |
| Dioxus 0.7 desktop/web app with styled compound components | `aeon-ui` (re-exports `aeon-dioxus`) | `features = ["dioxus"]` |
| Native GPU desktop renderer (plain Rust `TreeBuilder`) | `aeon-native` | default (`[]`) |
| Native GPU desktop renderer driving a Dioxus `VirtualDom` | `aeon-native` | `features = ["dioxus"]` |
| Framework-free Rust/WASM browser app + SSR/SEO shell | `aeon-web` | default |
| Native 3D viewport (`wgpu` + glTF) | `aeon-three` | default |
| Optional embedded Servo webview composited into `aeon-native` | `aeon-servo` | `features = ["servo"]` |

## Compatibility matrix

| Crate | Version | Target(s) | Key dependencies |
|-------|---------|-----------|------------------|
| `aeon-core` | `0.5.0` | Native, WASM, `no_std`-friendly core types | none |
| `aeon-primitives` | `0.5.0` | Native, WASM | `aeon-core` |
| `aeon-ui` | `0.6.0` | Native, WASM, SSR | `aeon-core`, `aeon-primitives` (+ optional `aeon-dioxus`, `dioxus 0.7`) |
| `aeon-dioxus` | `0.6.0` | Dioxus Desktop, Web, SSR | `aeon-core`, `aeon-primitives`, `dioxus 0.7` |
| `aeon-native` | `0.3.0` | Linux, macOS, Windows (GPU + headless) | `aeon-core`, `aeon-primitives`, `aeon-ui`, Taffy 0.9, Parley 0.6, Vello 0.6, Winit 0.30, wgpu 26 |
| `aeon-web` | `0.2.0` | WASM32 + native SSR/tests | `aeon-core`, `aeon-primitives`, `aeon-ui`, `web-sys` (wasm32) |
| `aeon-three` | `0.4.0` | Native (`wgpu 26`) | `aeon-core`, `wgpu 26`, `gltf 1.4` |
| `aeon-servo` | `0.2.0` | Native (`aeon-native`) | `aeon-core`, `aeon-native` (+ optional `servo 0.9`) |
| `aeon-brochure` | `0.2.0` | Native CLI / SSR HTML→PDF/PNG | `aeon-core`, `aeon-dioxus`, `aeon-ui`, `dioxus-ssr` |

## Minimal working example (20 lines)

```toml
[dependencies]
aeon-core = "0.5"
aeon-primitives = "0.5"
aeon-ui = "0.6"
```

```rust
use aeon_core::{anatomy::switch, part_attrs, AttrOptions};
use aeon_primitives::{toggle_state_attr, Actor, ToggleContext, ToggleEvent, ToggleMachine};

fn main() {
    let mut actor = Actor::<ToggleMachine>::new(ToggleContext::default());
    actor.send(ToggleEvent::Toggle);

    let snap = actor.snapshot();
    let state = toggle_state_attr(snap.context.checked, snap.value.interaction());
    let attrs = part_attrs(switch::SCOPE, switch::ROOT, AttrOptions::new().state(state));

    assert_eq!(attrs.scope, Some("switch"));
    assert_eq!(attrs.part, "root");
    assert_eq!(attrs.state.as_deref(), Some("checked idle"));

    // Pure CSS stylesheet keyed strictly on [data-aeon-*] attributes:
    let css = aeon_ui::aeon_css();
    assert!(css.contains("[data-aeon-scope=\"switch\"]"));
}
```

### Native desktop (`aeon-native`) & framework-free Web/SSR (`aeon-web`)

- **Native desktop:** Build an `AeonTree` directly with `aeon_native::TreeBuilder` and drive it with `aeon_native::run_tree_app` (or render offscreen with `HeadlessRenderer`).
- **Web / WASM / SSR:** Build DOM/HTML with `aeon_web::El`, serve SEO-ready HTML via `aeon_web::DocumentShell`, and mount in the browser with `aeon_web::WebRenderer` and `aeon_web::BrowserRouter`.

## Native renderer (`aeon-native`)

`aeon-native` is a Blitz-free native Rust renderer built on Taffy 0.9, Parley 0.6, Vello 0.6, and Winit 0.30 / wgpu 26. It projects directly from `AeonTree` (via `TreeBuilder` or the optional `dioxus` `VirtualDom` bridge) through a bounded native CSS cascade (`cssparser`/`selectors` with indexed selectors, custom properties, and media queries). See [docs/NATIVE_CSS.md](docs/NATIVE_CSS.md) for supported CSS features and intentional limits.

## Verification commands

```bash
# Run all workspace tests
cargo test --workspace

# Lint the entire workspace with Clippy
cargo clippy --workspace --all-targets -- -D warnings
```

## Docs

| Doc | Purpose |
|-----|---------|
| **[AGENTS.md](./AGENTS.md)** | Agent & contributor rules, crate map, and verification |
| **[docs/CONTRACTS.md](./docs/CONTRACTS.md)** | Enforced crate invariants, boundaries, and safe-update checklists |
| **[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md)** | Dependency layers, desktop/native/web targets, and render cycle |
| **[docs/MACHINES.md](./docs/MACHINES.md)** | Ground-truth table of every component's runtime driver |
| **[docs/NATIVE_CSS.md](./docs/NATIVE_CSS.md)** | Bounded native CSS projection and intentional limits |
| **[PHILOSOPHY.md](./PHILOSOPHY.md)** | Founding thesis (`UI = f(snapshot)`) |
| **[STATES.md](./STATES.md)** | Attribute & lifecycle contracts (async, button, field, scroll) |
| **[ACCESSIBILITY.md](./ACCESSIBILITY.md)** | Roles, keyboard navigation, and focus policies |
| **[docs/LAYOUT_COORDINATES.md](./docs/LAYOUT_COORDINATES.md)** | Normalized coordinate plane for responsive play surfaces |

## License

MIT
