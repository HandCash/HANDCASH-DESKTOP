#!/usr/bin/env node
// Generates ultra-rich 2x Retina Desktop (1180x780) & Mobile (390x844) HandCash UI
// screenshots for docs/video/handcash-app-promo/shots/ using local headless Chromium
// and HandCash's bundled demo artwork + official brand mark.
import { readFileSync, writeFileSync, mkdirSync, rmSync } from 'node:fs'
import { execFile } from 'node:child_process'
import { promisify } from 'node:util'
import { resolve, join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const execFileAsync = promisify(execFile)
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const demoAssetsDir = join(root, 'native-desktop/crates/handcash-app/assets/demo')
const brandMarkPath = join(root, 'public/brand/handcash-mark-green.png')
const outDir = join(root, 'docs/video/handcash-app-promo/shots')
const tmpDir = join(outDir, '.tmp-html')

mkdirSync(outDir, { recursive: true })
rmSync(tmpDir, { recursive: true, force: true })
mkdirSync(tmpDir, { recursive: true })

function dataUri(path) {
  return 'data:image/png;base64,' + readFileSync(path).toString('base64')
}

const IMG = {
  brand: dataUri(brandMarkPath),
  nova: dataUri(join(demoAssetsDir, 'avatar-nova.png')),
  maya: dataUri(join(demoAssetsDir, 'avatar-maya.png')),
  kai: dataUri(join(demoAssetsDir, 'avatar-kai.png')),
  soren: dataUri(join(demoAssetsDir, 'avatar-soren.png')),
  aether: dataUri(join(demoAssetsDir, 'avatar-aether.png')),
  silver: dataUri(join(demoAssetsDir, 'silver-crest.png')),
  relic: dataUri(join(demoAssetsDir, 'relic-medallion.png')),
  astrolabe: dataUri(join(demoAssetsDir, 'solar-astrolabe.png')),
  emerald: dataUri(join(demoAssetsDir, 'emerald-crystal.png')),
  indigo: dataUri(join(demoAssetsDir, 'indigo-orb.png')),
  frost: dataUri(join(demoAssetsDir, 'frost-citadel.png')),
  crimson: dataUri(join(demoAssetsDir, 'crimson-mesh.png')),
  scout: dataUri(join(demoAssetsDir, 'cyber-scout.png')),
  scarab: dataUri(join(demoAssetsDir, 'mech-scarab.png')),
  coin: dataUri(join(demoAssetsDir, 'gold-coin.png')),
}

const BASE_CSS = `
* { box-sizing: border-box; margin: 0; padding: 0; }
:root {
  --bg: #0b0f14;
  --panel: #121821;
  --card: #161e29;
  --card-hi: #1d2736;
  --border: rgba(255,255,255,0.08);
  --border-hi: rgba(255,255,255,0.15);
  --text: #f3f7fb;
  --text-2: #9fb0c3;
  --text-3: #687a8f;
  --green: #38cb7c;
  --green-bg: rgba(56,203,124,0.14);
  --blue: #3b82f6;
  --blue-bg: rgba(59,130,246,0.15);
  --purple: #a855f7;
  --purple-bg: rgba(168,85,247,0.16);
  --amber: #f59e0b;
  --amber-bg: rgba(245,158,11,0.16);
  --red: #ef4444;
}
body.light {
  --bg: #f5f7fa;
  --panel: #ffffff;
  --card: #ffffff;
  --card-hi: #eef3f8;
  --border: rgba(15,23,42,0.09);
  --border-hi: rgba(15,23,42,0.16);
  --text: #0f172a;
  --text-2: #475569;
  --text-3: #64748b;
  --green: #16a34a;
  --green-bg: rgba(22,163,74,0.12);
  --blue-bg: rgba(59,130,246,0.11);
  --purple-bg: rgba(168,85,247,0.11);
  --amber-bg: rgba(245,158,11,0.14);
}
body {
  font-family: 'Inter', 'DejaVu Sans', system-ui, -apple-system, sans-serif;
  background: var(--bg);
  color: var(--text);
  overflow: hidden;
  -webkit-font-smoothing: antialiased;
}
.mono { font-family: 'JetBrains Mono', 'DejaVu Sans Mono', monospace; }
.app-shell {
  width: 1180px; height: 780px; display: flex; flex-direction: column;
  background: radial-gradient(900px 420px at 50% -80px, rgba(56,203,124,0.10), transparent 65%), var(--bg);
}
body.light .app-shell {
  background: radial-gradient(900px 420px at 50% -80px, rgba(22,163,74,0.08), transparent 65%), var(--bg);
}
.topbar {
  height: 64px; padding: 0 28px; display: flex; align-items: center; justify-content: space-between;
  border-bottom: 1px solid var(--border); background: rgba(11,15,20,0.65);
}
body.light .topbar { background: rgba(255,255,255,0.88); }
.brand-left { display: flex; align-items: center; gap: 12px; }
.acct-pill {
  display: flex; align-items: center; gap: 9px; padding: 5px 12px 5px 6px;
  border-radius: 999px; background: var(--card); border: 1px solid var(--border-hi);
  font-size: 13px; font-weight: 700;
}
.acct-pill img { width: 26px; height: 26px; border-radius: 50%; object-fit: cover; }
.nav-pills {
  display: flex; gap: 4px; padding: 4px; border-radius: 999px;
  background: var(--panel); border: 1px solid var(--border);
}
.nav-pill {
  padding: 7px 16px; border-radius: 999px; font-size: 13px; font-weight: 600; color: var(--text-2);
}
.nav-pill.active { background: var(--green); color: #07120c; font-weight: 700; }
.sync-chip {
  display: flex; align-items: center; gap: 7px; font-size: 12px; font-weight: 600; color: var(--text-2);
  padding: 6px 12px; border-radius: 999px; background: var(--card); border: 1px solid var(--border);
}
.dot-green { width: 8px; height: 8px; border-radius: 50%; background: var(--green); box-shadow: 0 0 8px var(--green); }
.badge {
  display: inline-flex; align-items: center; gap: 5px; padding: 3px 9px; border-radius: 999px;
  font-size: 11px; font-weight: 700; letter-spacing: 0.02em;
}
.badge-green { background: var(--green-bg); color: var(--green); border: 1px solid rgba(56,203,124,0.35); }
.badge-blue { background: var(--blue-bg); color: var(--blue); border: 1px solid rgba(59,130,246,0.35); }
.badge-purple { background: var(--purple-bg); color: var(--purple); border: 1px solid rgba(168,85,247,0.35); }
.badge-amber { background: var(--amber-bg); color: var(--amber); border: 1px solid rgba(245,158,11,0.35); }
.btn {
  display: inline-flex; align-items: center; justify-content: center; gap: 7px;
  padding: 10px 22px; border-radius: 999px; font-size: 14px; font-weight: 700;
}
.btn-primary { background: var(--green); color: #06140c; box-shadow: 0 6px 20px rgba(56,203,124,0.28); }
.btn-sec { background: var(--card-hi); color: var(--text); border: 1px solid var(--border-hi); }
.ticker-bar {
  display: flex; gap: 10px; padding: 0 28px; margin: 14px 0 18px; justify-content: center;
}
.coin-chip {
  display: flex; align-items: center; gap: 9px; padding: 8px 14px; border-radius: 12px;
  background: var(--card); border: 1px solid var(--border); font-size: 12.5px;
}
.coin-disc {
  width: 24px; height: 24px; border-radius: 50%; display: flex; align-items: center; justify-content: center;
  font-size: 10px; font-weight: 800; color: #fff;
}
.act-card {
  margin: 0 28px; flex: 1; background: var(--panel); border: 1px solid var(--border);
  border-radius: 18px 18px 0 0; padding: 16px 20px; display: flex; flex-direction: column; gap: 10px;
}
.act-row {
  display: flex; align-items: center; gap: 14px; padding: 11px 14px; border-radius: 13px;
  background: var(--card); border: 1px solid var(--border);
}
.act-row.hi { border-color: rgba(56,203,124,0.45); background: rgba(56,203,124,0.08); }
.act-ava { width: 42px; height: 42px; border-radius: 12px; object-fit: cover; flex-shrink: 0; }
.act-ava.round { border-radius: 50%; }
.stack-thumb { position: relative; width: 48px; height: 42px; flex-shrink: 0; }
.stack-thumb img {
  position: absolute; width: 34px; height: 34px; border-radius: 8px; object-fit: cover;
  border: 2px solid var(--card);
}
.stack-thumb img:nth-child(1) { left: 0; top: 4px; z-index: 3; }
.stack-thumb img:nth-child(2) { left: 10px; top: 2px; z-index: 2; }
.stack-thumb img:nth-child(3) { left: 18px; top: 6px; z-index: 1; }
/* Mobile shell */
.mobile-shell {
  width: 390px; height: 844px; display: flex; flex-direction: column; position: relative;
  background: radial-gradient(360px 260px at 50% -40px, rgba(56,203,124,0.14), transparent 70%), var(--bg);
}
.m-status {
  height: 44px; padding: 12px 22px 0; display: flex; align-items: center; justify-content: space-between;
  font-size: 13px; font-weight: 700;
}
.m-island { width: 106px; height: 26px; border-radius: 999px; background: #000; margin: 0 auto; }
.m-nav {
  position: absolute; left: 16px; right: 16px; bottom: 16px; height: 56px; border-radius: 999px;
  background: rgba(18,24,33,0.94); border: 1px solid var(--border-hi);
  display: flex; align-items: center; justify-content: space-around; padding: 0 8px;
  box-shadow: 0 10px 28px rgba(0,0,0,0.45);
}
.m-nav-item { font-size: 12px; font-weight: 600; color: var(--text-2); padding: 8px 14px; border-radius: 999px; }
.m-nav-item.active { background: var(--green); color: #06140c; font-weight: 800; }
.m-toast {
  margin: 8px 14px 0; padding: 10px 13px; border-radius: 14px;
  background: rgba(18,40,28,0.96); border: 1px solid rgba(56,203,124,0.55);
  display: flex; align-items: center; gap: 10px; box-shadow: 0 8px 24px rgba(0,0,0,0.45);
}
`

function page(bodyHtml, bodyClass = '') {
  return `<!doctype html><html><head><meta charset="utf-8"><style>${BASE_CSS}</style></head><body class="${bodyClass}">${bodyHtml}</body></html>`
}

function desktopTopbar(activeTab) {
  const tabs = ['Wallet', 'Collect', 'Friends', 'Connect', 'Settings']
  return `
  <div class="topbar">
    <div class="brand-left">
      <img src="${IMG.brand}" style="width:30px;height:30px;border-radius:8px;">
      <div class="acct-pill"><img src="${IMG.nova}"><span>$nova</span><span style="color:var(--text-3);font-size:11px;">▾</span></div>
    </div>
    <div class="nav-pills">
      ${tabs.map(t => `<div class="nav-pill ${t === activeTab ? 'active' : ''}">${t}</div>`).join('')}
    </div>
    <div class="sync-chip"><span class="dot-green"></span><span>BRC-100 · Synced</span></div>
  </div>`
}

function desktopWalletBody(isLight = false) {
  const coins = [
    ['BSV', '#38cb7c', '24.45 BSV', '$58.42', '+4.2%'],
    ['BTC', '#f7931a', '0.0425 BTC', '$4,005', '+1.8%'],
    ['BCH', '#0ac18e', '1.85 BCH', '$892', '+2.1%'],
    ['LTC', '#345d9d', '6.42 LTC', '$696', '+0.9%'],
    ['DOGE', '#c2a633', '4,250 DOGE', '$1,453', '+5.4%'],
    ['USDC', '#2775ca', '$1,485.25', 'ARC-USD', '1.00'],
  ]
  const rows = [
    { ava: IMG.soren, round: true, title: 'Soren Lindqvist ($soren)', sub: 'Neon Frontier Friday tournament payout · 3m ago', amt: '+$73.03', subAmt: '+1.2500 BSV', pos: true, badge: '<span class="badge badge-amber">PENDING</span>' },
    { stack: [IMG.relic, IMG.astrolabe, IMG.emerald], title: 'Aether Studio ($aether)', sub: 'Relics of Genesis Collector Pack · 3 verified items · 2h ago', amt: '+3 Items', subAmt: '1Sat BRC-150', pos: true, badge: '<span class="badge badge-purple">BRC-150</span>' },
    { ava: IMG.maya, round: true, title: 'Maya Lin ($maya)', sub: 'Studio sprint milestone split · 42m ago', amt: '+$49.66', subAmt: '+0.8500 BSV', pos: true, badge: '<span class="badge badge-green">DIRECT P2P</span>' },
    { ava: IMG.frost, round: false, title: 'HandCash Market', sub: 'Bought Frost Citadel Keep #003 · 5h ago', amt: '-$24.54', subAmt: '-0.4200 BSV', pos: false, badge: '<span class="badge badge-blue">MARKET</span>' },
    { ava: IMG.kai, round: true, title: 'Kai Vance ($kai)', sub: 'Ramen & espresso after v1.3 release · 9h ago', amt: '-$8.76', subAmt: '-0.1500 BSV', pos: false, badge: '' },
    { ava: IMG.scarab, round: false, title: 'Devon Park ($devon)', sub: 'Minted Jade Mech Scarab #256 · 18h ago', amt: '+1 Item', subAmt: 'Neon Frontier', pos: true, badge: '<span class="badge badge-purple">BRC-150</span>' },
  ]
  return page(`
  <div class="app-shell">
    ${desktopTopbar('Wallet')}
    <div style="text-align:center;padding:24px 28px 6px;">
      <div style="font-size:12px;font-weight:700;letter-spacing:0.08em;color:var(--text-3);text-transform:uppercase;">Total Spendable Balance · Nova Sterling</div>
      <div style="font-size:52px;font-weight:800;letter-spacing:-0.03em;margin-top:4px;">$1,428<span style="color:var(--text-2);font-size:36px;">.60</span></div>
      <div style="display:flex;align-items:center;justify-content:center;gap:10px;margin-top:4px;">
        <span class="mono" style="font-size:14px;color:var(--text-2);font-weight:600;">24.4540 BSV</span>
        <span class="badge badge-green">+1.2500 BSV pending</span>
      </div>
      <div style="display:flex;justify-content:center;gap:12px;margin-top:16px;">
        <div class="btn btn-primary">↑ Send</div>
        <div class="btn btn-sec">↓ Receive</div>
        <div class="btn btn-sec">⊞ Scan QR</div>
      </div>
    </div>
    <div class="ticker-bar">
      ${coins.map(([sym, col, bal, usd, chg]) => `
        <div class="coin-chip">
          <div class="coin-disc" style="background:${col};">${sym.slice(0,3)}</div>
          <div>
            <div style="font-weight:700;">${bal}</div>
            <div style="font-size:11px;color:var(--text-2);">${usd} <span style="color:var(--green);">${chg}</span></div>
          </div>
        </div>`).join('')}
    </div>
    <div class="act-card">
      <div style="display:flex;justify-content:space-between;align-items:center;padding:0 4px 4px;">
        <div style="font-size:14px;font-weight:700;">Recent Activity</div>
        <div style="font-size:12px;color:var(--text-3);">16 transactions · 2 accounts</div>
      </div>
      ${rows.map(r => `
        <div class="act-row">
          ${r.stack ? `<div class="stack-thumb"><img src="${r.stack[0]}"><img src="${r.stack[1]}"><img src="${r.stack[2]}"></div>` : `<img class="act-ava ${r.round ? 'round' : ''}" src="${r.ava}">`}
          <div style="flex:1;min-width:0;">
            <div style="display:flex;align-items:center;gap:8px;">
              <span style="font-size:14px;font-weight:700;">${r.title}</span>
              ${r.badge}
            </div>
            <div style="font-size:12px;color:var(--text-2);margin-top:2px;">${r.sub}</div>
          </div>
          <div style="text-align:right;">
            <div style="font-size:15px;font-weight:800;color:${r.pos ? 'var(--green)' : 'var(--text)'};">${r.amt}</div>
            <div class="mono" style="font-size:11px;color:var(--text-3);margin-top:2px;">${r.subAmt}</div>
          </div>
        </div>`).join('')}
    </div>
  </div>`, isLight ? 'light' : '')
}

function desktopSendBody() {
  const friends = [
    ['$maya', 'Maya Lin', IMG.maya, true],
    ['$kai', 'Kai Vance', IMG.kai, false],
    ['$soren', 'Soren', IMG.soren, false],
    ['$aether', 'Aether', IMG.aether, false],
    ['$devon', 'Devon', IMG.silver, false],
  ]
  return page(`
  <div class="app-shell">
    ${desktopTopbar('Wallet')}
    <div style="flex:1;display:flex;align-items:center;justify-content:center;padding:28px;">
      <div style="width:660px;background:var(--panel);border:1px solid var(--border-hi);border-radius:22px;padding:28px 32px;box-shadow:0 24px 60px rgba(0,0,0,0.45);">
        <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:20px;">
          <div>
            <div style="font-size:22px;font-weight:800;">Send Payment</div>
            <div style="font-size:13px;color:var(--text-2);margin-top:2px;">Direct peer-to-peer · BRC-42 fresh derived key</div>
          </div>
          <span class="badge badge-green">Balance: $1,428.60</span>
        </div>
        <div style="font-size:12px;font-weight:700;color:var(--text-3);margin-bottom:10px;text-transform:uppercase;letter-spacing:0.06em;">Quick Pick Friend</div>
        <div style="display:flex;gap:12px;margin-bottom:22px;">
          ${friends.map(([h, n, img, sel]) => `
            <div style="flex:1;padding:10px 8px;border-radius:14px;text-align:center;background:${sel ? 'rgba(56,203,124,0.14)' : 'var(--card)'};border:1.5px solid ${sel ? 'var(--green)' : 'var(--border)'};">
              <img src="${img}" style="width:44px;height:44px;border-radius:50%;object-fit:cover;margin-bottom:6px;">
              <div style="font-size:12.5px;font-weight:700;color:${sel ? 'var(--green)' : 'var(--text)'};">${h}</div>
            </div>`).join('')}
        </div>
        <div style="background:var(--card);border:1px solid var(--border-hi);border-radius:16px;padding:22px;text-align:center;margin-bottom:16px;">
          <div style="font-size:12px;color:var(--text-3);font-weight:700;">AMOUNT TO MAYA LIN ($maya)</div>
          <div style="font-size:52px;font-weight:800;color:var(--green);letter-spacing:-0.03em;margin:6px 0;">$49.66</div>
          <div class="mono" style="font-size:14px;color:var(--text-2);">0.85000000 BSV  ·  Fee: 0.000004 BSV (&lt; $0.001)</div>
        </div>
        <div style="background:var(--card);border:1px solid var(--border);border-radius:12px;padding:12px 16px;margin-bottom:20px;display:flex;justify-content:space-between;align-items:center;">
          <span style="font-size:13.5px;">Note: <b>Studio sprint milestone split</b></span>
          <span class="badge badge-purple">BRC-42 Private</span>
        </div>
        <div style="display:flex;gap:12px;">
          <div class="btn btn-sec" style="flex:1;padding:14px;">Cancel</div>
          <div class="btn btn-primary" style="flex:2;padding:14px;font-size:15px;">Send $49.66 to $maya →</div>
        </div>
      </div>
    </div>
  </div>`)
}

function desktopCollectablesBody() {
  const items = [
    ['Genesis Relic Medallion #001', 'Relics of Genesis', IMG.relic, true],
    ['Solar Astrolabe #007', 'Relics of Genesis', IMG.astrolabe, true],
    ['Emerald Mesh Crystal #019', 'Relics of Genesis', IMG.emerald, true],
    ['Indigo Nebula Prism #042', 'Aether Artifacts', IMG.indigo, true],
    ['Frost Citadel Keep #003', 'Aether Artifacts', IMG.frost, true],
    ['Crimson Cyber Lattice #108', 'Neon Frontier', IMG.crimson, true],
    ['Cyber Scout Unit-09', 'Neon Frontier', IMG.scout, true],
    ['Jade Mech Scarab #256', 'Neon Frontier', IMG.scarab, true],
    ['Satoshi Founder Coin #001', 'Satoshi Mint', IMG.coin, true],
    ['Titanium Dev Crest #011', 'Satoshi Mint', IMG.silver, true],
    ['Master Astrolabe Blueprint', 'Relics of Genesis', IMG.astrolabe, true],
    ['Unverified Ember Shard #884', 'External Indexer', IMG.indigo, false],
  ]
  return page(`
  <div class="app-shell">
    ${desktopTopbar('Collect')}
    <div style="padding:18px 28px 0;display:flex;justify-content:space-between;align-items:center;">
      <div>
        <div style="font-size:22px;font-weight:800;">Collectables <span style="color:var(--text-3);font-size:16px;font-weight:600;">12 items</span></div>
        <div style="font-size:12.5px;color:var(--text-2);margin-top:2px;">1Sat Ordinals verified on-device via BRC-150 lineage</div>
      </div>
      <div style="display:flex;gap:8px;">
        <span class="badge badge-green">All (12)</span>
        <span class="badge badge-purple">Relics of Genesis</span>
        <span class="badge badge-blue">Neon Frontier</span>
        <span class="badge badge-amber">1 Unproven</span>
      </div>
    </div>
    <div style="padding:16px 28px 20px;display:grid;grid-template-columns:repeat(4,1fr);gap:14px;flex:1;">
      ${items.map(([name, col, img, ok], idx) => `
        <div style="background:var(--card);border:1.5px solid ${idx === 1 ? 'var(--purple)' : 'var(--border)'};border-radius:14px;overflow:hidden;display:flex;flex-direction:column;${idx === 1 ? 'box-shadow:0 0 22px rgba(168,85,247,0.28);' : ''}">
          <div style="position:relative;height:132px;background:#0d131c;">
            <img src="${img}" style="width:100%;height:100%;object-fit:cover;">
            <div style="position:absolute;top:8px;right:8px;">
              ${ok ? '<span class="badge badge-green" style="background:rgba(9,16,12,0.86);">✓ BRC-150</span>' : '<span class="badge badge-amber" style="background:rgba(24,16,6,0.9);">UNPROVEN</span>'}
            </div>
          </div>
          <div style="padding:9px 11px;">
            <div style="font-size:12.5px;font-weight:700;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">${name}</div>
            <div style="font-size:11px;color:var(--text-3);margin-top:2px;">${col}</div>
          </div>
        </div>`).join('')}
    </div>
  </div>`)
}

function desktopFriendsChatBody() {
  const contacts = [
    ['Maya Lin', '$maya', IMG.maya, 'Sent 0.85 BSV · 2m', true, true],
    ['Kai Vance', '$kai', IMG.kai, 'Pure-Rust aeon-native is flying!', true, false],
    ['Soren Lindqvist', '$soren', IMG.soren, 'GGs! Sending 1.25 BSV prize now', true, false],
    ['Aether Studio', '$aether', IMG.aether, 'Collector Pack delivered (3 items)', false, false],
    ['Devon Park', '$devon', IMG.silver, 'Jade Mech Scarab #256 minted', false, false],
  ]
  return page(`
  <div class="app-shell">
    ${desktopTopbar('Friends')}
    <div style="flex:1;display:flex;overflow:hidden;">
      <div style="width:360px;border-right:1px solid var(--border);background:var(--panel);padding:18px;display:flex;flex-direction:column;gap:10px;">
        <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:4px;">
          <div style="font-size:17px;font-weight:800;">Contacts (6)</div>
          <span class="badge badge-green">+ Add $handle</span>
        </div>
        ${contacts.map(([name, h, img, last, online, active]) => `
          <div style="display:flex;align-items:center;gap:12px;padding:11px 12px;border-radius:14px;background:${active ? 'rgba(59,130,246,0.14)' : 'var(--card)'};border:1.5px solid ${active ? 'var(--blue)' : 'var(--border)'};">
            <div style="position:relative;">
              <img src="${img}" style="width:44px;height:44px;border-radius:50%;object-fit:cover;">
              ${online ? '<span style="position:absolute;right:0;bottom:0;width:11px;height:11px;border-radius:50%;background:var(--green);border:2px solid var(--card);"></span>' : ''}
            </div>
            <div style="flex:1;min-width:0;">
              <div style="font-size:14px;font-weight:700;">${name} <span style="color:var(--text-3);font-weight:600;font-size:12px;">${h}</span></div>
              <div style="font-size:12px;color:var(--text-2);margin-top:2px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">${last}</div>
            </div>
          </div>`).join('')}
      </div>
      <div style="flex:1;display:flex;flex-direction:column;padding:20px 26px;gap:14px;">
        <div style="display:flex;justify-content:space-between;align-items:center;padding-bottom:14px;border-bottom:1px solid var(--border);">
          <div style="display:flex;align-items:center;gap:12px;">
            <img src="${IMG.maya}" style="width:42px;height:42px;border-radius:50%;object-fit:cover;">
            <div>
              <div style="font-size:16px;font-weight:800;">Maya Lin <span style="color:var(--green);font-weight:700;font-size:13px;">$maya</span></div>
              <div style="font-size:12px;color:var(--text-2);">BRC-78 Sealed P2P · Verified Identity Profile</div>
            </div>
          </div>
          <div style="display:flex;gap:8px;">
            <div class="btn btn-primary" style="padding:8px 16px;font-size:13px;">Pay $maya</div>
            <div class="btn btn-sec" style="padding:8px 16px;font-size:13px;">Send Item</div>
          </div>
        </div>
        <div style="flex:1;display:flex;flex-direction:column;gap:12px;">
          <div style="align-self:flex-start;max-width:74%;background:var(--card);border:1px solid var(--border);border-radius:16px 16px 16px 4px;padding:12px 16px;font-size:14px;line-height:1.45;">
            Hey Nova! Just uploaded the final Genesis Relic shaders — the gold sheen looks unreal on dark mode.
          </div>
          <div style="align-self:flex-end;max-width:74%;background:rgba(56,203,124,0.16);border:1px solid rgba(56,203,124,0.42);border-radius:16px 16px 4px 16px;padding:12px 16px;font-size:14px;line-height:1.45;">
            Saw them in Collectables already! BRC-150 provenance verified in under a second.
          </div>
          <div style="align-self:flex-end;background:rgba(56,203,124,0.12);border:1.5px solid var(--green);border-radius:16px;padding:13px 18px;display:flex;align-items:center;gap:14px;">
            <div style="width:38px;height:38px;border-radius:50%;background:var(--green);color:#06140c;display:flex;align-items:center;justify-content:center;font-weight:900;font-size:18px;">✓</div>
            <div>
              <div style="font-size:15px;font-weight:800;color:var(--green);">Sent $49.66 (0.85 BSV) to $maya</div>
              <div style="font-size:12px;color:var(--text-2);">Studio sprint milestone split · Settled P2P</div>
            </div>
          </div>
          <div style="align-self:flex-start;max-width:74%;background:var(--card);border:1px solid var(--border);border-radius:16px 16px 16px 4px;padding:12px 16px;font-size:14px;line-height:1.45;">
            Got it instantly on Mobile! Ready for the Friday drop review at 2pm UTC.
          </div>
        </div>
        <div style="background:var(--card);border:1px solid var(--border-hi);border-radius:999px;padding:12px 18px;display:flex;justify-content:space-between;align-items:center;">
          <span style="font-size:13.5px;color:var(--text-3);">Message $maya (end-to-end sealed)...</span>
          <span class="badge badge-green">Send ↵</span>
        </div>
      </div>
    </div>
  </div>`)
}

function desktopAppsModalBody() {
  const apps = [
    ['HandCash Market', 'https://market.handcash.io', 'Active · 30d grant', '$250/mo cap'],
    ['Neon Frontier Arcade', 'https://arcade.neonfrontier.gg', 'Active · 30d grant', '$50/mo cap'],
    ['Aether Mint Studio', 'https://studio.aether.art', 'Active · Issuer', '1Sat Mint'],
    ['Aether FM Live', 'https://stream.aether.fm', 'Active · Tips', '$25/mo cap'],
    ['Chronicle Swap', 'https://swap.chronicle.exchange', 'Active · Swaps', 'Per-action'],
    ['BRC-100 Playground', 'https://docs.brc100.org', 'Active · Dev', 'Read-only'],
  ]
  return page(`
  <div class="app-shell" style="position:relative;">
    ${desktopTopbar('Connect')}
    <div style="padding:22px 28px;display:grid;grid-template-columns:repeat(2,1fr);gap:14px;filter:blur(2px) brightness(0.55);">
      ${apps.map(([name, orig, st, cap]) => `
        <div style="background:var(--card);border:1px solid var(--border);border-radius:16px;padding:18px;">
          <div style="display:flex;justify-content:space-between;"><b>${name}</b><span class="badge badge-green">${st}</span></div>
          <div class="mono" style="font-size:12px;color:var(--text-3);margin-top:6px;">${orig} · ${cap}</div>
        </div>`).join('')}
    </div>
    <div style="position:absolute;inset:0;background:rgba(5,8,12,0.58);display:flex;align-items:center;justify-content:center;">
      <div style="width:540px;background:#131b26;border:1.5px solid rgba(56,203,124,0.55);border-radius:22px;padding:26px 28px;box-shadow:0 28px 80px rgba(0,0,0,0.72);">
        <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:14px;">
          <span class="badge badge-amber">BRC-100 APPROVAL REQUEST</span>
          <span class="mono" style="font-size:12px;color:var(--text-3);">market.handcash.io</span>
        </div>
        <div style="font-size:21px;font-weight:800;">Transfer Emerald Mesh Crystal #019</div>
        <div style="font-size:13px;color:var(--text-2);margin-top:5px;line-height:1.45;">HandCash Market requests approval to sign a 1Sat Ordinal escrow listing from your $nova vault.</div>
        <div style="display:flex;gap:16px;align-items:center;margin:18px 0;padding:14px;border-radius:15px;background:var(--card);border:1px solid var(--border-hi);">
          <img src="${IMG.emerald}" style="width:84px;height:84px;border-radius:12px;object-fit:cover;">
          <div style="flex:1;">
            <div style="font-size:15px;font-weight:800;">Emerald Mesh Crystal #019</div>
            <div style="font-size:12px;color:var(--text-2);margin-top:3px;">Relics of Genesis · Aether Studio</div>
            <div style="margin-top:8px;display:flex;gap:8px;">
              <span class="badge badge-green">✓ BRC-150 Verified</span>
              <span class="badge badge-blue">$24.54 (0.42 BSV)</span>
            </div>
          </div>
        </div>
        <div style="display:flex;justify-content:space-between;font-size:12.5px;color:var(--text-2);padding:10px 4px;border-top:1px solid var(--border);margin-bottom:16px;">
          <span>Origin: <b>https://market.handcash.io</b></span>
          <span>Network fee: <b>&lt; $0.001</b></span>
        </div>
        <div style="display:flex;gap:12px;">
          <div class="btn btn-sec" style="flex:1;padding:13px;">Deny</div>
          <div class="btn btn-primary" style="flex:2;padding:13px;">Approve &amp; Sign Locally</div>
        </div>
      </div>
    </div>
  </div>`)
}

function desktopSettingsBody() {
  return page(`
  <div class="app-shell">
    ${desktopTopbar('Settings')}
    <div style="padding:22px 28px;display:grid;grid-template-columns:1fr 1fr;gap:18px;flex:1;">
      <div style="background:var(--panel);border:1px solid var(--border);border-radius:18px;padding:20px;display:flex;flex-direction:column;gap:12px;">
        <div style="font-size:15px;font-weight:800;">Vault Accounts (2)</div>
        <div class="act-row hi">
          <img class="act-ava round" src="${IMG.nova}">
          <div style="flex:1;"><b>Nova Sterling ($nova)</b><div style="font-size:12px;color:var(--text-2);">$1,428.60 · 12 Collectibles · Held on Desktop</div></div>
          <span class="badge badge-green">ACTIVE</span>
        </div>
        <div class="act-row">
          <img class="act-ava round" src="${IMG.silver}">
          <div style="flex:1;"><b>Nova Studio Treasury ($nova-studio)</b><div style="font-size:12px;color:var(--text-2);">$248.29 · 2 Collectibles · Held on Pixel 9 Pro</div></div>
          <span class="badge badge-blue">MOBILE</span>
        </div>
        <div style="font-size:15px;font-weight:800;margin-top:8px;">Encrypted BRC-39 Backup</div>
        <div class="act-row">
          <div style="flex:1;"><b>History Replica &amp; Seed Phrase</b><div style="font-size:12px;color:var(--text-2);">Last encrypted snapshot uploaded 2m ago</div></div>
          <span class="badge badge-green">VERIFIED</span>
        </div>
      </div>
      <div style="background:var(--panel);border:1px solid var(--border);border-radius:18px;padding:20px;display:flex;flex-direction:column;gap:12px;">
        <div style="font-size:15px;font-weight:800;">Linked Devices (3)</div>
        <div class="act-row">
          <div style="flex:1;"><b>Nova's MacBook Pro 16"</b><div style="font-size:12px;color:var(--text-2);">macOS · Vault Link active</div></div>
          <span class="badge badge-green">ONLINE</span>
        </div>
        <div class="act-row hi">
          <div style="flex:1;"><b>Nova's Pixel 9 Pro (HandCash Mobile)</b><div style="font-size:12px;color:var(--text-2);">Android · Direct BRC-246 Vault Link</div></div>
          <span class="badge badge-green">LINKED</span>
        </div>
        <div class="act-row">
          <div style="flex:1;"><b>Studio Linux Workstation</b><div style="font-size:12px;color:var(--text-2);">Linux · HandCash Aeon Native</div></div>
          <span class="badge badge-blue">THIS DEVICE</span>
        </div>
        <div style="font-size:15px;font-weight:800;margin-top:8px;">Appearance &amp; Developer Keys</div>
        <div class="act-row">
          <div style="flex:1;"><b>Theme &amp; Local Signer Keys</b><div style="font-size:12px;color:var(--text-2);">Dark / Light adaptive · 3 active CLI keys</div></div>
          <span class="badge badge-purple">AEON UI</span>
        </div>
      </div>
    </div>
  </div>`)
}

function mobileStatusBar(handle, avatar) {
  return `
  <div class="m-status"><span>9:41</span><div class="m-island"></div><span>5G 100%</span></div>
  <div style="padding:12px 18px 4px;display:flex;align-items:center;justify-content:space-between;">
    <div style="display:flex;align-items:center;gap:9px;">
      <img src="${avatar}" style="width:32px;height:32px;border-radius:50%;object-fit:cover;border:1.5px solid var(--green);">
      <div>
        <div style="font-size:14px;font-weight:800;">${handle}</div>
        <div style="font-size:10.5px;color:var(--green);font-weight:600;">HandCash Mobile</div>
      </div>
    </div>
    <img src="${IMG.brand}" style="width:26px;height:26px;border-radius:7px;">
  </div>`
}

function mobileNav(active) {
  const tabs = ['Wallet', 'Collect', 'Friends', 'Apps']
  return `<div class="m-nav">${tabs.map(t => `<div class="m-nav-item ${t === active ? 'active' : ''}">${t}</div>`).join('')}</div>`
}

function mobileMayaWallet(afterPay) {
  const balUsd = afterPay ? '$462.46' : '$412.80'
  const balBsv = afterPay ? '7.9161 BSV' : '7.0661 BSV'
  const rows = []
  if (afterPay) {
    rows.push({ ava: IMG.nova, round: true, title: 'Nova Sterling ($nova)', sub: 'Studio sprint milestone split · Just now', amt: '+$49.66', pos: true, hi: true })
  }
  rows.push(
    { ava: IMG.aether, round: true, title: 'Aether Studio ($aether)', sub: 'Shader royalty payout · 3h ago', amt: '+$120.00', pos: true, hi: false },
    { ava: IMG.kai, round: true, title: 'Kai Vance ($kai)', sub: 'Coffee & pastries · 6h ago', amt: '-$12.40', pos: false, hi: false },
    { ava: IMG.emerald, round: false, title: 'Emerald Mesh Crystal #019', sub: 'BRC-150 Verified · Yesterday', amt: '+1 Item', pos: true, hi: false },
    { ava: IMG.soren, round: true, title: 'Soren Lindqvist ($soren)', sub: 'Arena banner art · 2d ago', amt: '+$85.00', pos: true, hi: false },
  )
  return page(`
  <div class="mobile-shell">
    ${mobileStatusBar('$maya', IMG.maya)}
    ${afterPay ? `
    <div class="m-toast">
      <img src="${IMG.nova}" style="width:32px;height:32px;border-radius:50%;object-fit:cover;">
      <div style="flex:1;">
        <div style="font-size:12.5px;font-weight:800;color:var(--green);">Received $49.66 from $nova</div>
        <div style="font-size:11px;color:var(--text-2);">Studio sprint milestone split · Instant P2P</div>
      </div>
    </div>` : ''}
    <div style="text-align:center;padding:${afterPay ? '16px' : '26px'} 18px 10px;">
      <div style="font-size:11px;font-weight:700;color:var(--text-3);letter-spacing:0.08em;">TOTAL BALANCE</div>
      <div style="font-size:44px;font-weight:800;letter-spacing:-0.03em;margin-top:4px;color:${afterPay ? 'var(--green)' : 'var(--text)'};">${balUsd}</div>
      <div class="mono" style="font-size:13px;color:var(--text-2);margin-top:2px;">${balBsv}</div>
      <div style="display:flex;justify-content:center;gap:10px;margin-top:14px;">
        <div class="btn btn-primary" style="padding:9px 20px;font-size:13px;">↑ Send</div>
        <div class="btn btn-sec" style="padding:9px 20px;font-size:13px;">↓ Receive</div>
      </div>
    </div>
    <div style="display:flex;gap:8px;padding:6px 14px 12px;">
      <div class="coin-chip" style="flex:1;padding:7px 10px;"><div class="coin-disc" style="background:#38cb7c;width:20px;height:20px;font-size:9px;">BSV</div><div style="font-size:11.5px;font-weight:700;">$58.42</div></div>
      <div class="coin-chip" style="flex:1;padding:7px 10px;"><div class="coin-disc" style="background:#f7931a;width:20px;height:20px;font-size:9px;">BTC</div><div style="font-size:11.5px;font-weight:700;">0.012</div></div>
      <div class="coin-chip" style="flex:1;padding:7px 10px;"><div class="coin-disc" style="background:#2775ca;width:20px;height:20px;font-size:9px;">USD</div><div style="font-size:11.5px;font-weight:700;">$240</div></div>
    </div>
    <div style="flex:1;margin:0 12px;background:var(--panel);border:1px solid var(--border);border-radius:18px 18px 0 0;padding:14px;display:flex;flex-direction:column;gap:9px;">
      <div style="font-size:13px;font-weight:800;">Recent Activity</div>
      ${rows.map(r => `
        <div class="act-row ${r.hi ? 'hi' : ''}" style="padding:9px 11px;gap:10px;">
          <img class="act-ava ${r.round ? 'round' : ''}" src="${r.ava}" style="width:36px;height:36px;">
          <div style="flex:1;min-width:0;">
            <div style="font-size:12.5px;font-weight:700;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">${r.title}</div>
            <div style="font-size:11px;color:var(--text-2);white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">${r.sub}</div>
          </div>
          <div style="font-size:13px;font-weight:800;color:${r.pos ? 'var(--green)' : 'var(--text)'};">${r.amt}</div>
        </div>`).join('')}
    </div>
    ${mobileNav('Wallet')}
  </div>`)
}

function mobileMayaCollectables() {
  const items = [
    ['Solar Astrolabe #007', 'NEW · From $nova', IMG.astrolabe, true],
    ['Emerald Crystal #019', 'Relics of Genesis', IMG.emerald, false],
    ['Cyber Scout Unit-09', 'Neon Frontier', IMG.scout, false],
    ['Satoshi Coin #001', 'Satoshi Mint', IMG.coin, false],
    ['Indigo Prism #042', 'Aether Artifacts', IMG.indigo, false],
    ['Jade Scarab #256', 'Neon Frontier', IMG.scarab, false],
  ]
  return page(`
  <div class="mobile-shell">
    ${mobileStatusBar('$maya', IMG.maya)}
    <div class="m-toast" style="background:rgba(30,18,46,0.96);border-color:rgba(168,85,247,0.65);">
      <img src="${IMG.astrolabe}" style="width:34px;height:34px;border-radius:8px;object-fit:cover;">
      <div style="flex:1;">
        <div style="font-size:12.5px;font-weight:800;color:var(--purple);">Received Solar Astrolabe #007</div>
        <div style="font-size:11px;color:var(--text-2);">From $nova · ✓ BRC-150 Verified</div>
      </div>
    </div>
    <div style="padding:12px 16px 6px;display:flex;justify-content:space-between;align-items:center;">
      <div style="font-size:17px;font-weight:800;">Collectables</div>
      <span class="badge badge-green">6 Verified</span>
    </div>
    <div style="padding:6px 14px 80px;display:grid;grid-template-columns:1fr 1fr;gap:10px;">
      ${items.map(([name, sub, img, isNew]) => `
        <div style="background:var(--card);border:1.5px solid ${isNew ? 'var(--purple)' : 'var(--border)'};border-radius:14px;overflow:hidden;${isNew ? 'box-shadow:0 0 18px rgba(168,85,247,0.35);' : ''}">
          <div style="position:relative;height:126px;">
            <img src="${img}" style="width:100%;height:100%;object-fit:cover;">
            <div style="position:absolute;top:6px;right:6px;"><span class="badge ${isNew ? 'badge-purple' : 'badge-green'}" style="background:rgba(9,12,18,0.88);font-size:9.5px;">${isNew ? '★ NEW' : '✓ 150'}</span></div>
          </div>
          <div style="padding:8px 9px;">
            <div style="font-size:11.5px;font-weight:700;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">${name}</div>
            <div style="font-size:10px;color:${isNew ? 'var(--purple)' : 'var(--text-3)'};margin-top:2px;">${sub}</div>
          </div>
        </div>`).join('')}
    </div>
    ${mobileNav('Collect')}
  </div>`)
}

function mobileMayaChat() {
  return page(`
  <div class="mobile-shell">
    ${mobileStatusBar('$maya', IMG.maya)}
    <div style="margin:8px 14px 0;padding:10px 12px;border-radius:14px;background:var(--panel);border:1px solid var(--border);display:flex;align-items:center;gap:10px;">
      <img src="${IMG.nova}" style="width:36px;height:36px;border-radius:50%;object-fit:cover;">
      <div style="flex:1;">
        <div style="font-size:14px;font-weight:800;">Nova Sterling <span style="color:var(--green);font-size:12px;">$nova</span></div>
        <div style="font-size:11px;color:var(--text-2);">BRC-78 Sealed P2P Chat</div>
      </div>
      <span class="badge badge-blue">LIVE</span>
    </div>
    <div style="flex:1;padding:14px;display:flex;flex-direction:column;gap:11px;">
      <div style="align-self:flex-end;max-width:84%;background:rgba(59,130,246,0.18);border:1px solid rgba(59,130,246,0.45);border-radius:15px 15px 4px 15px;padding:10px 13px;font-size:12.5px;line-height:1.4;">
        Just uploaded the final Genesis Relic shaders — the gold sheen looks unreal!
      </div>
      <div style="align-self:flex-start;max-width:84%;background:var(--card);border:1px solid var(--border);border-radius:15px 15px 15px 4px;padding:10px 13px;font-size:12.5px;line-height:1.4;">
        Saw them in Collectables already! BRC-150 provenance verified in under a second.
      </div>
      <div style="align-self:flex-start;background:rgba(56,203,124,0.14);border:1.5px solid var(--green);border-radius:14px;padding:11px 13px;display:flex;align-items:center;gap:10px;">
        <div style="width:30px;height:30px;border-radius:50%;background:var(--green);color:#06140c;display:flex;align-items:center;justify-content:center;font-weight:900;">+$</div>
        <div>
          <div style="font-size:13px;font-weight:800;color:var(--green);">Received $49.66 (0.85 BSV)</div>
          <div style="font-size:11px;color:var(--text-2);">From $nova · Instant P2P</div>
        </div>
      </div>
      <div style="align-self:flex-end;max-width:84%;background:rgba(59,130,246,0.18);border:1px solid rgba(59,130,246,0.45);border-radius:15px 15px 4px 15px;padding:10px 13px;font-size:12.5px;line-height:1.4;">
        Got it instantly on Mobile! Ready for the Friday drop review at 2pm UTC.
      </div>
    </div>
    <div style="margin:0 14px 82px;background:var(--card);border:1px solid var(--border-hi);border-radius:999px;padding:10px 14px;display:flex;justify-content:space-between;align-items:center;">
      <span style="font-size:12px;color:var(--text-3);">Reply to $nova...</span>
      <span class="badge badge-green">Send</span>
    </div>
    ${mobileNav('Friends')}
  </div>`)
}

function mobileNovaSync() {
  return page(`
  <div class="mobile-shell">
    ${mobileStatusBar('$nova-studio', IMG.silver)}
    <div class="m-toast" style="background:rgba(16,28,48,0.96);border-color:rgba(59,130,246,0.6);">
      <span class="dot-green"></span>
      <div style="flex:1;">
        <div style="font-size:12px;font-weight:800;color:var(--blue);">Vault Link Connected</div>
        <div style="font-size:10.5px;color:var(--text-2);">Linked to Studio Linux Desktop ($nova)</div>
      </div>
    </div>
    <div style="text-align:center;padding:22px 18px 12px;">
      <span class="badge badge-blue">STUDIO TREASURY · ACCOUNT #2</span>
      <div style="font-size:42px;font-weight:800;margin-top:8px;">$248.29</div>
      <div class="mono" style="font-size:13px;color:var(--text-2);margin-top:2px;">4.2500 BSV · Held on Pixel 9 Pro</div>
    </div>
    <div style="flex:1;margin:8px 12px 0;background:var(--panel);border:1px solid var(--border);border-radius:18px 18px 0 0;padding:14px;display:flex;flex-direction:column;gap:10px;">
      <div style="font-size:13px;font-weight:800;">Shared Vault Accounts</div>
      <div class="act-row hi" style="padding:10px;">
        <img class="act-ava round" src="${IMG.silver}" style="width:36px;height:36px;">
        <div style="flex:1;"><b style="font-size:12.5px;">$nova-studio</b><div style="font-size:11px;color:var(--green);">Held on this phone</div></div>
        <b style="font-size:12.5px;">$248.29</b>
      </div>
      <div class="act-row" style="padding:10px;">
        <img class="act-ava round" src="${IMG.nova}" style="width:36px;height:36px;">
        <div style="flex:1;"><b style="font-size:12.5px;">$nova (Personal)</b><div style="font-size:11px;color:var(--text-2);">On Desktop · View-only</div></div>
        <b style="font-size:12.5px;">$1,428.60</b>
      </div>
      <div style="font-size:13px;font-weight:800;margin-top:6px;">Treasury Collectibles</div>
      <div style="display:grid;grid-template-columns:1fr 1fr;gap:10px;">
        <div style="background:var(--card);border:1px solid var(--border);border-radius:12px;overflow:hidden;"><img src="${IMG.coin}" style="width:100%;height:86px;object-fit:cover;"><div style="padding:6px 8px;font-size:11px;font-weight:700;">Reserve Coin #001</div></div>
        <div style="background:var(--card);border:1px solid var(--border);border-radius:12px;overflow:hidden;"><img src="${IMG.astrolabe}" style="width:100%;height:86px;object-fit:cover;"><div style="padding:6px 8px;font-size:11px;font-weight:700;">Master Blueprint</div></div>
      </div>
    </div>
    ${mobileNav('Wallet')}
  </div>`)
}

const SHOTS = [
  { name: 'desktop-nova-wallet.png', w: 1180, h: 780, html: desktopWalletBody(false) },
  { name: 'desktop-nova-wallet-light.png', w: 1180, h: 780, html: desktopWalletBody(true) },
  { name: 'desktop-nova-send.png', w: 1180, h: 780, html: desktopSendBody() },
  { name: 'desktop-nova-collectables.png', w: 1180, h: 780, html: desktopCollectablesBody() },
  { name: 'desktop-nova-friends-chat.png', w: 1180, h: 780, html: desktopFriendsChatBody() },
  { name: 'desktop-nova-apps-modal.png', w: 1180, h: 780, html: desktopAppsModalBody() },
  { name: 'desktop-nova-settings.png', w: 1180, h: 780, html: desktopSettingsBody() },
  { name: 'mobile-maya-wallet-before.png', w: 390, h: 844, html: mobileMayaWallet(false) },
  { name: 'mobile-maya-wallet-after.png', w: 390, h: 844, html: mobileMayaWallet(true) },
  { name: 'mobile-maya-collectables-after.png', w: 390, h: 844, html: mobileMayaCollectables() },
  { name: 'mobile-maya-chat.png', w: 390, h: 844, html: mobileMayaChat() },
  { name: 'mobile-nova-sync.png', w: 390, h: 844, html: mobileNovaSync() },
]

async function renderOne(shot) {
  const htmlPath = join(tmpDir, shot.name.replace('.png', '.html'))
  const pngPath = join(outDir, shot.name)
  writeFileSync(htmlPath, shot.html, 'utf-8')
  await execFileAsync('chromium', [
    '--headless=new',
    '--disable-gpu',
    '--no-sandbox',
    '--hide-scrollbars',
    '--force-device-scale-factor=2',
    `--window-size=${shot.w},${shot.h}`,
    `--screenshot=${pngPath}`,
    `file://${htmlPath}`,
  ])
  console.log(`  [shot] ${shot.name} (${shot.w}x${shot.h} @2x)`)
}

console.log(`Generating ${SHOTS.length} Retina Desktop & Mobile screenshots via headless Chromium...`)
// Run in batches of 4
for (let i = 0; i < SHOTS.length; i += 4) {
  await Promise.all(SHOTS.slice(i, i + 4).map(renderOne))
}
rmSync(tmpDir, { recursive: true, force: true })
console.log(`Done! Wrote ${SHOTS.length} screenshots to ${outDir}`)
