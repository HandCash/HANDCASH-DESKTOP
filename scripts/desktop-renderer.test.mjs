import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8')

test('Linux packaging explicitly selects aeon-native, not the legacy Cargo default', () => {
  const source = read('package-native-desktop.mjs')
  assert.ok(source.includes("['build', '--release', '-p', 'handcash-app', '--no-default-features', '--features', 'aeon', '--bin', 'handcash-aeon']"))
  assert.match(source, /const binName = useDioxusNative\s*\? 'handcash-aeon'/)
  assert.ok(!source.includes("'--bin', 'handcash-native'"))
})

test('Linux development runs the same renderer before waiting for Vite', () => {
  const source = read('dev-native-desktop.mjs')
  const linux = source.slice(source.indexOf("if (process.platform === 'linux')"), source.indexOf('await waitTcp(5173)'))
  assert.ok(linux.includes("'--no-default-features', '--features', 'aeon'"))
  assert.ok(linux.includes("'--bin', 'handcash-aeon'"))
  assert.ok(linux.includes('process.exit(0)'))
  const dev = read('dev.mjs')
  assert.ok(dev.indexOf("if (process.platform === 'linux')") < dev.indexOf('await freeDevPort()'))
})
