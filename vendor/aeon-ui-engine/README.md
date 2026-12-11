# Aeon UI

**Statechart-driven UI — clear for humans, precise for agents.**

**State is defined first. UI represents the totality of that definition.**

> **Coding agents:** read **[AGENTS.md](./AGENTS.md)** first, then [docs/AI.md](./docs/AI.md) and [docs/INDEX.md](./docs/INDEX.md). Human overview below.

Aeon UI models interactive behavior as executable [statecharts](https://www.theseus.fi/bitstream/handle/10024/334118/Thanh_Nguyen.pdf?sequence=2&isAllowed=y), publishes **deterministic JSON schemas** for Generative UI, exposes production-ready headless compound components, and ships a styled layer powered by **[Panda CSS](https://panda-css.com)** slot recipes aligned with `@aeon-ui/core` anatomy. Every primitive projects a full machine snapshot onto the DOM — structure, copy, and `data-aeon-state` stay in sync.

## Packages

| Package | Purpose |
|---------|---------|
| `@aeon-ui/core` | Anatomy tokens, `data-aeon-*` attributes, machine helpers |
| `@aeon-ui/primitives` | XState machines (toggle, dialog, tabs, accordion, async, button lifecycle, field) |
| `@aeon-ui/react` | React headless bindings |
| `@aeon-ui/schemas` | JSON Schema catalog + agent system prompts |
| `@aeon-ui/cli` | `npx aeon-ui init` · `link` · `migrate` — Cursor rules, scoped package link, migration checklist |
| `@aeon-ui/panda` | Design tokens, `defineSlotRecipe` styles, generated `styled-system` |
| `@aeon-ui/ui` | Styled components (`aeonButton`, `aeonAccordion`, …) |
| `@aeon-ui/vue` | Vue 3 headless adapter (v0.1: Switch + `useAeonMachine`) |
| `@aeon-ui/solid` | Solid headless adapter (v0.1: Switch + `useAeonMachine`) |
| `@aeon-ui/svelte` | Svelte headless adapter (v0.1: Switch + `useAeonMachine`) |

**Catalog (React):** Button, Switch, Checkbox, Dialog, Tabs, Accordion, Select, Combobox, Async, Field, Scroll, Menu, Popover, Tooltip, Toast, **Separator**, **Progress**, **RadioGroup**, **Slider**, **PinInput** — see [COMPONENTS.md](./COMPONENTS.md).

## Quick start

Teach an AI agent first (optional but recommended):

```bash
npx aeon-ui init
```

Migrating an existing app? Scan for known workarounds and write a checklist:

```bash
npx aeon-ui migrate
```

The monorepo is published on npm as **`aeon-ui-engine`** (bundles all `@aeon-ui/*` workspace packages). Postinstall links `node_modules/@aeon-ui/*` so **Next.js and Vite** resolve imports without aliases:

```bash
npm install aeon-ui-engine react react-dom xstate @xstate/react
# re-link if needed: npx aeon-ui link
```

```tsx
// app/layout.tsx or main.tsx
import 'aeon-ui-engine/aeon.css'
```

**Next.js** — add `transpilePackages` for `@aeon-ui/ui`, `@aeon-ui/react`, `@aeon-ui/core`, `@aeon-ui/primitives`, `@aeon-ui/panda`, and use `"use client"` for interactive components.

**Vite (optional)** — `aeonUiVitePlugin()` still helps with optimizeDeps; linking alone is enough for `@aeon-ui/*` resolution:

```ts
// vite.config.ts
import { aeonUiVitePlugin } from 'aeon-ui-engine/vite'
export default defineConfig({
  plugins: [react(), aeonUiVitePlugin()],
})
```

Full setup guide: **[CONSUMER.md](./CONSUMER.md)**.

Open [https://github.com/GenericCPU/aeon-ui](https://github.com/GenericCPU/aeon-ui) for the repo. The marketing demo lives at [https://aeon-ui.com](https://aeon-ui.com) — set `VITE_SITE_ORIGIN` to that origin in Vercel so Open Graph previews resolve the social image in `apps/demo/public/` correctly.

After changing recipes or tokens in `packages/panda`:

```bash
pnpm codegen
```

## Styling (Panda CSS)

Recipes live in `packages/panda/src/recipes/` and map to core anatomy parts (`accordion`, `dialog`, `tabs`, …). The styled layer applies them:

```tsx
import { aeonAccordion } from '@aeon-ui/panda/styled-system/recipes'

const styles = aeonAccordion()
// styles.root, styles.itemTrigger, …
```

Apps import generated CSS once, then runtime theme overrides (required for light/dark):

```tsx
import '@aeon-ui/panda/styles.css'
import '@aeon-ui/panda/theme-runtime.css'
import '@aeon-ui/panda/scrollbars.css'
import '@aeon-ui/panda/chrome.css'
```

Legacy `--aeon-*` CSS variables are still emitted on `:root` for landing layout and gradual migration.

## Themes (light / dark × mood)

Edit **`packages/panda/src/theme/themes.config.ts`** — one entry per mood (`default`, `signal`, `berry`, `slate`, `neon`, …), each with `light` + `dark` palette fields. Run `pnpm codegen` in `packages/panda` to regenerate `theme-runtime.css`.

```ts
// themes.config.ts — add a mood
{
  id: 'brand',
  label: 'Brand',
  description: 'Your product',
  light: { bg: '#f5f5f5', surface: '#fff', border: '#ddd', text: '#111', muted: '#666', accent: '#3366ff' },
  dark: { bg: '#0a0a0a', surface: '#141414', border: '#333', text: '#eee', muted: '#999', accent: '#6699ff' },
}
```

Runtime API:

```ts
import { applyAeonTheme, AEON_THEMES } from '@aeon-ui/panda/themes'

applyAeonTheme('ocean', 'light')
```

Built-in moods: **Aeon**, **Signal**, **Dusk**, **Calm**, **Ocean**, **Ember**, **Frost**, **Dawn**, **Forest**, **Noir**. The demo uses a custom **Select** (not the OS dropdown) plus a Light/Dark rail.

**Focus policy:** `chrome.css` shows focus rings only for keyboard (`:focus-visible`). Selected tabs, pressed buttons, and open selects use surface tint — not a focus “circle” on click.

## Docs

| Doc | Purpose |
|-----|---------|
| **[AGENTS.md](./AGENTS.md)** | **LLM/agent entry — rules, workflows, naming** |
| [docs/INDEX.md](./docs/INDEX.md) | Full documentation map |
| [docs/MACHINES.md](./docs/MACHINES.md) | Machine vs prop vs `useState` (ground truth) |
| [docs/LAYOUT_COORDINATES.md](./docs/LAYOUT_COORDINATES.md) | Responsive play surfaces — normalized coordinate plane |
| [docs/COMPONENT_CHECKLIST.md](./docs/COMPONENT_CHECKLIST.md) | Add or change a component (ordered steps) |
| [COMPONENTS.md](./COMPONENTS.md) | What ships today vs planned |
| [INTEGRATION.md](./INTEGRATION.md) | Headless, Panda, Tailwind |
| [PUBLISHING.md](./PUBLISHING.md) | npm release checklist |
| [FRAMEWORKS.md](./FRAMEWORKS.md) | React now; adapter contract |
| [ACCESSIBILITY.md](./ACCESSIBILITY.md) | Roles, focus, checklist |

## Philosophy & state catalog

Read [PHILOSOPHY.md](./PHILOSOPHY.md) and **[STATES.md](./STATES.md)** — gaps traditional UI leaves implicit (empty vs idle, button pending/success, orthogonal field regions) and how Aeon models them.

**UI = f(state).** Define every stable condition in the chart; build UI that expresses the whole definition, not a fragment of it.

### Async region (Content faces)

```tsx
import { Async, Content, Button, Progress } from '@aeon-ui/ui'
import { asyncStatusToContentState, useAsyncContext } from '@aeon-ui/react'

function AsyncSurface() {
  const { status, send } = useAsyncContext()
  return (
    <Content.Root state={asyncStatusToContentState(status)} align="center">
      <Content.Pending>
        <Progress.Root indeterminate>
          <Progress.Track>
            <Progress.Range />
          </Progress.Track>
        </Progress.Root>
      </Content.Pending>
      <Content.Empty>Nothing here</Content.Empty>
      <Content.Error>Failed</Content.Error>
      <Content.Success>Done</Content.Success>
      {status === 'idle' ? <Content.Body>Ready when you are</Content.Body> : null}
      <Button.Root onClick={() => send({ type: 'FETCH' })}>Load</Button.Root>
    </Content.Root>
  )
}

<Async.Root>
  <AsyncSurface />
</Async.Root>
```

See [docs/PRIMITIVE_COVERAGE.md](./docs/PRIMITIVE_COVERAGE.md).

## App data: optional store

Apps **can** keep shared entity data in one `createAeonStore` (optional). Charts, machines, and `data-aeon-state` work without it — HandCash and Alignity stay on their own machines and `createChartCache` until they choose the store. When you do use it: every entity once, by id, in its slice; components read through selectors; every change is an event.

```tsx
import { createAeonStore, defineSlice, entityAttrs, queryAttrs, webStorageAdapter } from '@aeon-ui/primitives'
import { useAeonQuery, useAeonSelector } from '@aeon-ui/react'

export const store = createAeonStore({
  id: 'wallet-app',
  slices: { payments: defineSlice<Payment>({ idOf: (p) => p.id, load: (query) => api.payments(query), ttl: 30_000 }) },
  persist: { adapter: webStorageAdapter(), version: 1 },
  sync: (send) => api.onPayment((p) => send({ type: 'ENTITY.UPSERT', slice: 'payments', entities: [p] })),
})

function Payments() {
  const result = useAeonQuery(store, 'payments', 'recent') // loads once per key, shared by every reader
  return <ul {...queryAttrs(result)}>{result.entities.map((p) => <PaymentRow key={p.id} id={p.id} />)}</ul>
}

function PaymentRow({ id }: { id: string }) {
  const payment = useAeonSelector(store, (s) => s.slices.payments.byId[id]) // re-renders only when this payment changes
  const slice = useAeonSelector(store, (s) => s.slices.payments)
  return <li {...entityAttrs(slice, 'payments', id)}>{payment?.amount}</li>
}
```

- **Writes:** `ENTITY.UPSERT`, `ENTITY.PATCH` and `ENTITY.REMOVE` change entities directly. `WRITE.BEGIN` applies a change at once and marks it `pending` until `WRITE.CONFIRM`, or until `WRITE.ROLLBACK` puts the old value back and marks the entity `failed`.
- **Queries:** `QUERY.FETCH`, `QUERY.REFRESH` and `QUERY.INVALIDATE { query | tag }` run on the chart cache's states (`idle`, `loading`, `ready`, `stale`, `refreshing`, `failed`). `STORE.INVALIDATE` reloads every watched query (for reconnect or window focus). `STORE.CLEAR` drops all data, running loads and the saved copy (for lock or account switch).
- **Persistence:** only confirmed values are saved, after a short quiet delay. A `version` bump runs `migrate`; without one, older saved data is dropped. Data written during start-up wins over the saved copy. Slices with `persist: false` stay in memory.
- **Charts:** invoke `store.actor` with `input: { select }` to get `STORE.UPDATE` whenever the selection changes. Store events sent to it are forwarded to the store.
- **When used — never stored:** if you adopt the store, ids, slice names and entity fields at any depth that name secrets, keys, seeds, passwords or spend are refused. Apps that skip the store are unaffected.

## Example

```tsx
import { Dialog, Button, Switch } from '@aeon-ui/ui'

<Switch.Root defaultChecked>
  <Switch.Control><Switch.Thumb /></Switch.Control>
  <Switch.Label>Notifications</Switch.Label>
</Switch.Root>

<Dialog.Root>
  <Dialog.Trigger><Button.Root>Open</Button.Root></Dialog.Trigger>
  <Dialog.Backdrop />
  <Dialog.Positioner>
    <Dialog.Content>
      <Dialog.Title>Title</Dialog.Title>
      <Dialog.CloseTrigger>Close</Dialog.CloseTrigger>
    </Dialog.Content>
  </Dialog.Positioner>
</Dialog.Root>
```

Headless usage:

```tsx
import { Dialog } from '@aeon-ui/react'
```

## License

MIT
