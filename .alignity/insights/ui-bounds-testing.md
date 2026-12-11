---
name: ui-bounds-testing
when: adding or changing HandCash UI components, layouts, UX flows, or RSI fixtures
---
Always simulate both lower bounds (empty/single items, minimal text, no art) and upper bounds (multiples/54+ items, long text/hostnames, multi-issuer pills) for every UI state across desktop (1120px) and compact (420px) viewports in dark and light modes.
Check descendant visual footprints (including aria-hidden facepiles) for sibling overlap and container clipping, and settle async use_resource work before asserting layout invariants.
