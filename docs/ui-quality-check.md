# Unified UI Quality Gate

`scripts/ui-quality-check.mjs` is the single, zero-dependency programmatic UI quality gate for HandCash Desktop (`handcash-aeon`). It runs over `handcash-rsi` renders (`.state.json` + `.png`) and emits an Alignity-compatible `scorecard.json`, wired into `.alignity/rsi.json`.

## Pipeline division of labor

| Tool | Role | In `.alignity/rsi.json`? |
| --- | --- | --- |
| `handcash-rsi` | Headless `aeon-native` renderer + DOM/layout/style/contrast oracle across `screens`, `identity`, `permissions`, `onboarding`, `ux-flows` | Yes (`renderCommand`) |
| `scripts/ui-quality-check.mjs` | Unified objective gate: layout + 5 UX rubric checks + pure-Node PNG checks + golden pixel diff + Alignity scorecard | Yes (`evalCommand`) |
| `scripts/jev-ui-review.mjs` + `scripts/ui-facts.mjs` | TS/React source-level Aeon architecture linter (needs `JEV_API_KEY` + network; not rendered UI) | No (kept separate for TS/Mobile) |
| `scripts/check-*.mjs` | Legacy Playwright HTML/CSS snippets | No (superseded by headless `handcash-rsi`) |

## Rubric checks (100-point scorecard)

1. **Geometry & overflow** (`25pt`): renderer `overflows`, `clipping`, `occlusions`, `overlaps`, `collapsed`, `section_overlaps`, `card_issues`, `hero_issues`, `invalid_rects`, `layout_overflows`, `sibling_overlaps`, `collapsed_controls`, zero-size/overflowing rects (ignoring non-rect metadata like `receive_qr_luma`/`receive_qr_spread`), `status_pill_label` containment, and landmark overlaps.
2. **Spacing & density** (`15pt`): `details_panels` consecutive row gaps (default max `28px`), `expand_details_content`/`expand_details` height ratio (`>= 45%` when panel `>= 160px`), and PNG interior flat dead-space band check (default max `220px`).
3. **Alignment & icon centering** (`15pt`): renderer `misalignments` and `component_issues` (including icon centering in `.wallet-nav-chrome-btn`), plus `collapsed_tiles` / `*_icon` / `*_avatar` centering.
4. **Typography & truncation** (`10pt`): `truncated_titles`, `header_title`/`top_bar_title`/`app_bar_title` containment, and `metadata_issues`.
5. **Structured layout / wall of text** (`10pt`): `wall_of_text` entries and unstructured `text_blocks` (`> 320` chars or `> 6` lines without heading/controls/card).
6. **Action placement & nav** (`10pt`): inline `confirm`/`drop` actions outside `action_bar`, plus `nav_errors`, `public_id_issues`, `action_errors`, `focus_safety_issues`, `tab_selection_issues`, and `state_errors`.
7. **Visual & theme parity** (`10pt`): `visual_issues`, `unpainted_images`, `border_luma` bounds, dark/light `border_luma` inversion, pure-Node PNG blank/flat detection, and dark/light PNG mean-luma delta (`>= 25`).
8. **Golden screenshot diff** (`5pt`): pure-Node 8-bit RGB/RGBA PNG diff against `--baseline` (skipped cleanly when no baseline exists or `--skip-diff` is passed).

## Running locally

```bash
# Unified gate + scorecard on all rendered screens
node scripts/ui-quality-check.mjs --dir .alignity/renders-screens --group screens --skip-diff --scorecard .alignity/renders-screens/scorecard.json

# JSON report (safe on large outputs)
node scripts/ui-quality-check.mjs --dir .alignity/renders-screens --group screens --skip-diff --json

# Check identity or ux-flows outputs in mixed directories
node scripts/ui-quality-check.mjs --dir .alignity/renders --group identity --skip-diff

# Create/update golden baseline and diff against it
node scripts/ui-quality-check.mjs --dir .alignity/renders-screens --baseline .alignity/golden-screens --update-golden
node scripts/ui-quality-check.mjs --dir .alignity/renders-screens --baseline .alignity/golden-screens

# Unit tests
node --test scripts/ui-quality-check.test.mjs
```

## Options

| Flag | Default | Description |
| --- | --- | --- |
| `--dir <path>` (or positional) | `.alignity/renders-screens` | Directory containing `*.state.json` and `*.png` renders |
| `--group <prefix>` | none | Only inspect files starting with `<prefix>--` |
| `--baseline <path>` | `.alignity/golden-screens` | Directory containing approved golden PNGs |
| `--scorecard <path>` | none | Write Alignity-compatible `scorecard.json` |
| `--update-golden` | `false` | Copy matching PNGs into `--baseline` and exit |
| `--widths <list>` | `1120,420` | Comma-separated viewport widths |
| `--themes <list>` | `dark,light` | Comma-separated themes |
| `--threshold <n>` | `8` | Per-channel pixel delta tolerance (`0–255`) |
| `--max-diff-pct <n>` | `0.5` | Max allowed percentage of differing pixels |
| `--max-dead-space <px>` | `220` | Max interior flat vertical band in PNG |
| `--strict-coverage` | `false` | Fail on missing `width × theme` shots |
| `--skip-diff` | `false` | Skip golden PNG diff even when `--baseline` exists |
| `--skip-png-checks` | `false` | Skip pixel-level PNG sanity checks |
| `--json` | `false` | Emit structured JSON report |

## Optional manual triage

When a shot fails the deterministic gate, you can inspect the flagged PNG directly or run Alignity's `rsi_image_audit` local tool / attach it to a vision model for qualitative follow-up. These remain advisory and never replace the deterministic gate.
