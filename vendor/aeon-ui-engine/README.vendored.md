# Vendored aeon-ui-engine

Pinned copy of **aeon-ui-engine 1.12.0, `v1.12.0` at d2d39b6** (`d2d39b668f0d13a0071b8c1e51a1d4b24c3a6072`, tag `45dbfcf233a7944639004c0c2369c17027066a7d`) from `GenericCPU/aeon-ui`: its root docs, `tsconfig.base.json`, `packages/` and `scripts/`, including upstream's generated `packages/panda/styled-system` (Panda 2). The files match that tag, keeping Desktop's 8-line `list-row` grid-column/grid-row slot placement patch from `8cce7b5d` (`packages/panda/src/recipes/list-row.ts` and `packages/panda/styled-system/styles.css`).

Desktop CI installs via `file:vendor/aeon-ui-engine` so release builds do not need npm publish or GitHub cross-repo checkout.

1.12.0 windows long lists on a TanStack virtualizer and fixes React Error #185 in `useWindowedRange` for padded lists without a `data-aeon-window-pad="start"` spacer child (`2bee515`). Once published on npm, Desktop can switch `package.json` back to the registry and delete this folder.
