import fs from 'node:fs'
import path from 'node:path'
import { describe, expect, it } from 'vitest'

const source = fs.readFileSync(path.join(__dirname, 'DeviceSignInPanel.tsx'), 'utf8')

describe('BRC-100 migration entry panel', () => {
  it('retires legacy app sign-in QR and email flows', () => {
    expect(source).not.toMatch(/type="email"/)
    expect(source).not.toMatch(/requestSigninCode|startNewDeviceSignin|autoComplete="one-time-code"/)
    expect(source).not.toMatch(/startScanLoginSession|runScanLoginRelay|scan-login-qr|signinEmail/)
  })

  it('directs existing wallets to BRC-100 secure migration or recovery phrase', () => {
    expect(source).toContain('BRC-100')
    expect(source).toContain('Use recovery phrase')
  })
})
