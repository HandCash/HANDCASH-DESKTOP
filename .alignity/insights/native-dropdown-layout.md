---
name: native-dropdown-layout
when: changing native dropdown positioning or account-menu layout
if: native-desktop/crates/handcash-app
---
Avoid `calc(100% + …)` for native top insets: use `top: 100%` plus margin, including theme overrides; explicitly set column layout and full-width account rows.
Verify computed Aeon-native geometry and hit-testing through every scrolled row; SSR markup alone cannot catch offscreen or sideways menus.
