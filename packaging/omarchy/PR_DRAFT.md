# Upstream PR Draft: `omacom/omarchy-pkgs` (`handcash-bin`)

> **Do not open or push this PR yet.** Wait until the `rust` branch is merged to `main` and a fresh GitHub Release tag (e.g. `v1.3.726` or newer — **never** `v1.3.718`) has published both `HandCash-<ver>-x64-linux.zip` and `HandCash-<ver>-arm64-linux.zip`.
>
> **Scope:** `omacom/omarchy-pkgs` only (no `omacom/omarchy` menu PR; once published in `[omarchy]`, `handcash-bin` automatically appears in **Install → Package** and works with `omarchy-pkg-add handcash-bin` / `omarchy-pkg-add handcash`).

## 1. Wire checksums from the fresh GitHub Release

```bash
./packaging/omarchy/update-from-release.sh vX.Y.Z
```

This downloads both `HandCash-X.Y.Z-x64-linux.zip` and `HandCash-X.Y.Z-arm64-linux.zip` from `https://github.com/HandCash/HANDCASH-DESKTOP/releases/tag/vX.Y.Z`, replaces the placeholder `sha256sums_x86_64`, and updates `pkgver` + all three `sha256sums*` arrays in `packaging/omarchy/PKGBUILD`.

## 2. Files to add in a fork of `omacom/omarchy-pkgs` (`master`)

Copy the recipe into `pkgbuilds/handcash-bin/`:

- `pkgbuilds/handcash-bin/PKGBUILD` ← `packaging/omarchy/PKGBUILD`
- `pkgbuilds/handcash-bin/handcash.desktop` ← `packaging/omarchy/handcash.desktop`
- `pkgbuilds/handcash-bin/.omarchy/package.json` ← `packaging/omarchy/.omarchy/package.json`

Regenerate `release/owners.json` using the repo's generator:

```bash
./bin/release-owners handcash-bin
./tests/recipe-hygiene.py
./bin/release-owners --check
```

Expected entry added to `release/owners.json` (verified via `./bin/release-owners handcash-bin && ./bin/release-owners --check`):

```diff
  {"dir":"gtk2","pkgbase":"gtk2","arches":["aarch64"],"names":["gtk2"],"provides":["libgailutil.so","libgdk-x11-2.0.so","libgtk-x11-2.0.so"],"replaces":[]},
+ {"dir":"handcash-bin","pkgbase":"handcash-bin","arches":["aarch64","x86_64"],"names":["handcash-bin"],"provides":["handcash"],"replaces":[]},
  {"dir":"helium-browser-bin","pkgbase":"helium-browser-bin","arches":["aarch64","x86_64"],"names":["helium-browser-bin"],"provides":["helium-browser-beta-bin"],"replaces":[]},
```

## 3. Suggested PR title & body

**Target:** `omacom/omarchy-pkgs` base `master` (single package PR touching only `pkgbuilds/handcash-bin/` and `release/owners.json`)

**Title:**
`Add handcash-bin X.Y.Z`

**Body:**
```markdown
Adds `handcash-bin` (provides/conflicts `handcash`) for `x86_64` and `aarch64` from official `HandCash/HANDCASH-DESKTOP` GitHub Releases.

### Summary
- Pure-Rust HandCash Desktop wallet (`handcash-aeon` on `aeon-native` + `handcash-webview` helper, zero Electron / zero Node runtime).
- Installs bundle to `/opt/handcash`, launcher wrapper to `/usr/bin/handcash`, Freedesktop desktop entry (`StartupWMClass=handcash`), scalable SVG icon + pixmap PNG, and third-party notices/licenses.
- Adds `.omarchy/package.json` with GitHub release watch (`HandCash/HANDCASH-DESKTOP`, `allow_prerelease: true` while BETA releases remain marked prerelease) and updates `release/owners.json`.

### Verification
- Built cleanly with `makepkg` on `aarch64` (Omarchy) with real `sha256sums` for all sources and verified isolated runtime launch.
- Verified against `omacom/omarchy-pkgs` checks: `bin/build-matrix handcash-bin`, `bin/release-owners --check`, `tests/recipe-hygiene.py`, `tests/package-metadata.sh`, `tests/pinned-sources.sh`, `tests/pkgname-unique.sh`, `tests/pgp-keys-vendored.sh`, `helpers/package-owners.sh` (`check_package_owners`), and `desktop-file-validate`.
```
