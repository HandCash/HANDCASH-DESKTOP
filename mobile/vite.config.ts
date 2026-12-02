import { defineConfig, type Rollup } from 'vite'
import react from '@vitejs/plugin-react'
import { aeonUiOptimizeDeps, aeonUiViteAliases } from 'aeon-ui-engine/vite'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const DESKTOP_ROOT = path.resolve(__dirname, '..')
const DESKTOP_SRC = path.join(DESKTOP_ROOT, 'src')
const DESKTOP_AEON = path.join(DESKTOP_ROOT, 'vendor/aeon-ui-engine')

/**
 * One Aeon engine for both shells.
 *
 * `aeonUiViteAliases()` resolves against Mobile's own `aeon-ui-engine` pin,
 * which drifts from the copy Desktop vendors and develops against. A
 * Positioner prop added in `vendor/` simply vanished on the phone: the shell
 * built an engine that had never heard of it, dropped it into the DOM spread,
 * and fell back to the trigger anchor. Rebase every engine alias onto
 * Desktop's vendored tree so the two shells cannot diverge again.
 *
 * Panda 2 emits `styled-system/{css,recipes}/index.js` where the pinned engine names
 * `index.mjs`; an alias with no Desktop counterpart fails the build rather
 * than falling back to the pinned engine (that fallback lost `aeonProse`).
 */
function desktopAeonAliases() {
  const marker = `${path.sep}aeon-ui-engine${path.sep}`
  return aeonUiViteAliases().map((alias) => {
    const to = String(alias.replacement)
    const at = to.lastIndexOf(marker)
    if (at === -1) return alias
    const rebased = path.join(DESKTOP_AEON, to.slice(at + marker.length))
    const found = [rebased, rebased.replace(/\.mjs$/, '.js')].find((p) =>
      fs.existsSync(p),
    )
    if (!found) {
      throw new Error(
        `[aeon] ${String(alias.find)} has no counterpart in Desktop's vendored engine (${rebased})`,
      )
    }
    return { ...alias, replacement: found }
  })
}

/**
 * `@bsv/verifast` glue (page and worker) loads `bdk-core.wasm` from its own
 * chunk directory by that exact name, so that one asset keeps it unhashed.
 */
const assetFileNames = (asset: Rollup.PreRenderedAsset): string =>
  asset.names.includes('bdk-core.wasm')
    ? 'assets/[name][extname]'
    : 'assets/[name]-[hash][extname]'

// Desktop sources ship a Desktop semver constant; the Mobile shell must show its own.
const pkg = JSON.parse(
  fs.readFileSync(path.join(__dirname, 'package.json'), 'utf8'),
) as { version: string }

export default defineConfig({
  plugins: [react()],
  worker: {
    // Wallet Toolbox 2.13 splits its worker bundle; IIFE cannot represent
    // Rollup's resulting multi-chunk graph.
    format: 'es',
    rollupOptions: { output: { assetFileNames } },
  },
  base: './',
  define: {
    __APP_VERSION__: JSON.stringify(pkg.version),
    // Same scrypt-ts shims as Desktop — hardened collectable sends need them.
    'process.env.NETWORK': JSON.stringify(''),
    'process.env.BASEURL': JSON.stringify(''),
    'process.env.NODE_ENV': JSON.stringify(process.env.NODE_ENV ?? 'production'),
    'process.env': JSON.stringify({
      NETWORK: '',
      BASEURL: '',
      NODE_ENV: process.env.NODE_ENV ?? 'production',
    }),
  },
  resolve: {
    alias: [
      ...desktopAeonAliases(),
      // @aeon-ui/tree is newer than the published engine Mobile pins, so the
      // rebase above has nothing to move. Alias it straight to Desktop's vendor.
      {
        find: '@aeon-ui/tree',
        replacement: path.join(DESKTOP_AEON, 'packages/tree/src/index.ts'),
      },
      { find: '@', replacement: DESKTOP_SRC },
      // `<Profiler onRender>` is a no-op in the plain production build; the
      // profiling build keeps it so `[render]` lines name the slow surface.
      { find: /^react-dom\/client$/, replacement: 'react-dom/profiling' },
      // Named UI core — single alias for sibling Desktop sources.
      {
        find: /^@handcash\/wallet-ui\/(.*)/,
        replacement: path.join(DESKTOP_SRC, '$1'),
      },
      {
        find: /^@handcash\/wallet-ui$/,
        replacement: path.join(DESKTOP_SRC, 'App.tsx'),
      },
      // Prefer Mobile node_modules when bundling Desktop sources (Desktop
      // node_modules may be absent during a parallel/clean mobile-only build).
      // Exact-match only — prefix aliases break @bsv/sdk package exports
      // (e.g. @bsv/sdk/primitives/AESGCM → dist/esm/...).
      // One owned wallet engine for both shells.
      {
        find: /^@handcash\/wallet-engine$/,
        replacement: path.resolve(
          DESKTOP_ROOT,
          'packages/wallet-engine/dist/index.mjs',
        ),
      },
      {
        find: /^@bsv\/sdk$/,
        replacement: path.resolve(__dirname, 'node_modules/@bsv/sdk'),
      },
      {
        find: /^@bsv\/verifast$/,
        replacement: path.resolve(__dirname, 'node_modules/@bsv/verifast'),
      },
      // Same as Desktop — scrypt-ts Provider extends EventEmitter.
      {
        find: /^events$/,
        replacement: path.resolve(__dirname, 'node_modules/events/events.js'),
      },
      {
        find: /^buffer$/,
        replacement: path.resolve(__dirname, 'node_modules/buffer/index.js'),
      },
    ],
    dedupe: [
      'react',
      'react-dom',
      'xstate',
      '@xstate/react',
      '@bsv/sdk',
      '@handcash/wallet-engine',
    ],
  },
  optimizeDeps: {
    ...aeonUiOptimizeDeps(),
    include: [
      ...(aeonUiOptimizeDeps().include ?? []),
      'react',
      'react-dom',
      '@bsv/sdk',
      '@handcash/wallet-engine',
      '@zxing/browser',
      '@zxing/library',
      'qrcode',
      'buffer',
      'events',
    ],
    exclude: [...(aeonUiOptimizeDeps().exclude ?? []), '@bsv/verifast'],
  },
  server: {
    port: 5174,
    host: true,
    fs: {
      allow: [DESKTOP_ROOT, __dirname],
    },
  },
  // `[loaf]` freeze lines name the function that held the main thread; mangled
  // identifiers would make every name meaningless in uploaded logs.
  esbuild: { minifyIdentifiers: false },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    rollupOptions: { output: { assetFileNames } },
  },
})
