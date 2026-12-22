# UI Quality Check Harness

`scripts/ui-quality-check.mjs` is a lightweight, zero-dependency programmatic UI quality check harness built on top of `handcash-rsi` renders (`.alignity/renders-screens/`).

## What it checks

1. **Layout & style assertions** across desktop (`1120px`) and mobile (`420px`) widths in `dark` and `light` themes:
   - Renderer-reported issue lists in each `.state.json`: `overlaps`, `clipping`, `occlusions`, `overflows`, `collapsed`, `misalignments`, `component_issues`, `nav_errors`, and `visual_issues`.
   - Geometry sanity on `layout.rects`: zero-size controls (`width <= 0 || height <= 0`), horizontal/top viewport overflow, `status_pill_label` containment inside `status_pill`, and pairwise overlap checks between key landmarks (`status_pill` vs `wallet_balance`, and `wallet_nav_stage` vs `bsv_carousel` on desktop widths).
   - **Collapsed tile icon centering** (`tile_icon_off_center`): checks `layout.collapsed_tiles` entries and paired `collapsed_tile*` / `*_icon` or `*_avatar` rects so icons/avatars stay centered inside square collapsed tiles without empty side gaps.
   - **Expand details vertical spacing** (`excessive_vertical_spacing`): checks `layout.details_panels` consecutive row gaps (default max `28px`) and flags `expand_details_content` using less than `45%` of an `expand_details` panel's height when the panel is `>= 160px`.
   - **Truncated top-bar/header titles** (`truncated_title`): checks `layout.truncated_titles` and ensures `header_title`, `top_bar_title`, and `app_bar_title` stay contained inside their parent bars.
   - **Misplaced actions** (`misplaced_action`): when `layout.rects.action_bar` exists, flags inline `confirm`/`drop` action rects sitting outside the shared action bar.
   - Theme/contrast sanity: flags extreme `border_luma` values and per-fixture dark/light luma inversions.
   - Coverage matrix: tracks whether every fixture has all requested `width × theme` shots (`--strict-coverage` turns missing shots into failures).
2. **Golden screenshot diff check**:
   - Uses a pure-Node PNG decoder (`zlib` inflate + scanline unfiltering for 8-bit RGB/RGBA PNGs) with no external dependencies.
   - Flags dimension mismatches and any PNG where more than `--max-diff-pct` of pixels exceed per-channel `--threshold`.

## Running locally

```bash
# 1. Run layout & style assertions against existing renders
node scripts/ui-quality-check.mjs --dir .alignity/renders-screens

# 2. Emit JSON report (useful for CI or tooling)
node scripts/ui-quality-check.mjs --dir .alignity/renders-screens --json

# 3. Create or refresh a golden baseline from approved renders
node scripts/ui-quality-check.mjs --dir .alignity/renders-screens --baseline .alignity/golden-screens --update-golden

# 4. Run full check including golden screenshot diff
node scripts/ui-quality-check.mjs --dir .alignity/renders-screens --baseline .alignity/golden-screens
```

### Options

| Flag | Default | Description |
| --- | --- | --- |
| `--dir <path>` | `.alignity/renders-screens` | Directory containing `*.state.json` and `*.png` renders |
| `--baseline <path>` | `.alignity/golden-screens` | Directory containing approved golden PNGs |
| `--update-golden` | `false` | Copy current PNGs into `--baseline` and exit |
| `--widths <list>` | `1120,420` | Comma-separated viewport widths to check |
| `--themes <list>` | `dark,light` | Comma-separated themes to check |
| `--threshold <n>` | `8` | Per-channel pixel delta tolerance (`0–255`) |
| `--max-diff-pct <n>` | `0.5` | Max allowed percentage of differing pixels |
| `--strict-coverage` | `false` | Fail if any fixture is missing a `width × theme` shot |
| `--skip-diff` | `false` | Skip golden PNG diff even when `--baseline` exists |
| `--json` | `false` | Output structured JSON instead of summary text |

### Unit tests

```bash
node --test scripts/ui-quality-check.test.mjs
```

## Optional vision-model rubric check

After the programmatic check passes (or to triage flagged screenshots), you can pair the JSON report with a vision-model rubric check:

1. **Local automated image audit** (via Alignity's `rsi_image_audit` local tool): pass a rendered PNG and its paired `.state.json` to inspect luma, contrast, edge density, and clipping signals.
2. **Vision LLM rubric review**: attach the flagged `.png` alongside its `.state.json` excerpt and ask the model to score each criterion 1–5 with concrete defects:
   - **Collapsed tile icon centering**: icons and avatars sit optically and geometrically centered inside square collapsed tiles with balanced side margins (no empty side gaps).
   - **Density & vertical spacing**: expand-details panels and cards stay compact and balanced with no excessive vertical gaps or dead space between rows.
   - **Structured layout (no wall of text)**: screens use structured cards, clear visual hierarchy, and visible primary controls rather than dense, unstructured paragraphs.
   - **Typography & header truncation**: readable font sizes with no truncated titles, unexpected ellipses, or clipped headings in top bars/headers.
   - **Action placement & consistency**: confirmation and destructive/drop actions live in the shared action bar (never inline in card bodies), with uniform button variants, aligned icons/labels, and visible focus/disabled states.
   - **Contrast & theme parity**: legible text/borders in both dark and light themes with no washed-out surfaces.
