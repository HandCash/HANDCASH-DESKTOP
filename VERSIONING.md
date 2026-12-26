# Versioning & Releases

HandCash Desktop uses semantic versioning (`MAJOR.MINOR.PATCH`) tracked in the root [`VERSION`](VERSION) file.

| Bump | When |
| --- | --- |
| **patch** (`2.0.0` → `2.0.1`) | Bug fixes, packaging/updater fixes, documentation |
| **minor** (`2.0.0` → `2.1.0`) | Backwards-compatible features |
| **major** (`2.x.x` → `3.0.0`) | Breaking wallet, storage, or protocol changes |

## Release Artifacts

Pushing a `vX.Y.Z` tag triggers GitHub Actions workflows that build and publish release archives to [GitHub Releases](https://github.com/HandCash/HANDCASH-DESKTOP/releases):

| Platform | Workflow | Artifact |
| --- | --- | --- |
| Linux (`x64`, `arm64`) | [`.github/workflows/release-linux.yml`](.github/workflows/release-linux.yml) | `HandCash-<version>-<arch>-linux.zip` + `omarchy-pkgbuild-<tag>` artifact |
| macOS (`arm64`, `x64`) | [`.github/workflows/release-mac.yml`](.github/workflows/release-mac.yml) | `HandCash-<version>-mac.dmg` / `.zip` |
| Windows (`x64`) | [`.github/workflows/release-windows.yml`](.github/workflows/release-windows.yml) | `HandCash-<version>-x64-win.zip` |
| Release manifest | [`.github/workflows/release-manifest.yml`](.github/workflows/release-manifest.yml) | Checksums and update manifest |

## Release Flow

1. Update `VERSION` and add release notes to `CHANGELOG.md`.
2. Commit to `master` and create an annotated or lightweight tag `vX.Y.Z`.
3. Push `master` and the tag:

```bash
git push origin master && git push origin vX.Y.Z
```

To package locally for the current OS (requires Node.js for the packaging wrapper):

```bash
node scripts/package-native-by-os.mjs
```

## Promoting Nightly to Master

When staging changes on `nightly`, promote into `master`, bump `VERSION`, and tag in one step:

```bash
./scripts/promote-nightly.sh patch   # or minor / major (add --push to push master, nightly, and tag)
```

## Omarchy (`handcash-bin`)

- Every `v*` tag build in [`.github/workflows/release-linux.yml`](.github/workflows/release-linux.yml) publishes **both** `x64` and `arm64` Linux release zips (required by `omacom/omarchy-pkgs` `handcash-bin`) and emits a validated `omarchy-pkgbuild-<tag>` bundle.
- Once `handcash-bin` is merged in `omacom/omarchy-pkgs`, its `.omarchy/package.json` upstream watch automatically tracks new `HandCash/HANDCASH-DESKTOP` tags.
- To sync `packaging/omarchy/PKGBUILD` locally after a release publishes both Linux zips: `./packaging/omarchy/update-from-release.sh vX.Y.Z` (validated by `scripts/check-omarchy-packaging.sh`, which also runs in CI).
- To backfill a single Linux arch on an existing tag without clobbering a signed archive, run `release-linux.yml` via `workflow_dispatch` with `tag=vX.Y.Z` and `arches=arm64` (or `x64`).

## Notes

- Download links use the GitHub Releases API (which includes prereleases) rather than `/releases/latest/` when prereleases are active.
- Do not bump `VERSION` on `master` without publishing a matching `vX.Y.Z` GitHub release if in-app update checks are expected to resolve that version.
