#!/usr/bin/env node
// Local Kokoro-82M-v1.0-ONNX narration for the HandCash Desktop app promo/demo video.
import { writeFileSync, mkdirSync, rmSync } from 'node:fs'
import { createRequire } from 'node:module'
import { homedir } from 'node:os'
import { resolve, join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const alignity = resolve(process.argv[2] ?? '/home/spider/Work/alignity')
const modelsDir = resolve(process.argv[3] ?? join(homedir(), '.config/AlignityNative/models'))
const voice = process.argv[4] ?? 'am_michael'
const speed = Number(process.argv[5] ?? '1.03')
const videoDir = join(root, 'docs/video/handcash-app-promo')
const outDir = join(videoDir, 'kokoro')
const FPS = 30
const RATE = 24000

rmSync(outDir, { recursive: true, force: true })
mkdirSync(outDir, { recursive: true })

const SCENES = [
  {
    id: 'overview',
    tag: 'OVERVIEW',
    title: 'Meet HandCash',
    source: 'Desktop & Mobile · Self-Custodial',
    leadIn: 0.45,
    tailPad: 0.75,
    caption: 'One native Bitcoin wallet for macOS, Windows, Linux, iOS, and Android — keys stay on your device.',
    narration: 'Meet HandCash — a self-custodial Bitcoin wallet built natively for Desktop and Mobile. Balances, tokens, collectibles, friends, and apps stay fast, calm, and private, while keys never leave your device.',
  },
  {
    id: 'wallet-activity',
    tag: 'DASHBOARD',
    title: 'Multi-Coin Balances & Activity',
    source: 'BSV · BTC · BCH · LTC · DOGE · USDC',
    leadIn: 0.4,
    tailPad: 0.75,
    caption: 'Live portfolio tracking paired with friend avatars, stacked drops, and instant payouts.',
    narration: 'Everything starts on the dashboard. Track B S V alongside Bitcoin, Bitcoin Cash, Litecoin, Dogecoin, and U S D C in real time. Below, activity stays alive with friend avatars, stacked collector packs, and incoming payouts the moment they land.',
  },
  {
    id: 'p2p-payment',
    tag: 'INSTANT PAYMENT',
    title: 'Desktop to Mobile in Seconds',
    source: '$nova → $maya · Direct P2P',
    leadIn: 0.4,
    tailPad: 0.75,
    caption: 'Pay any $handle directly from Desktop to Mobile with a fresh key and sub-cent fees.',
    narration: 'Watch two wallets interact live. Nova sends forty-nine sixty-six from Desktop directly to Maya on Mobile using her handle. Each payment derives a fresh local key and settles peer-to-peer in under a second for a fraction of a cent.',
  },
  {
    id: 'p2p-collectibles',
    tag: 'COLLECTIBLES',
    title: 'Verified Digital Items',
    source: 'On-Device Provenance · Zero Indexer',
    leadIn: 0.4,
    tailPad: 0.75,
    caption: 'Transfer items with full creator lineage checked automatically on the receiving phone.',
    narration: 'Digital items move just as effortlessly. Nova sends Solar Astrolabe zero zero seven from Desktop to Maya on Mobile with its complete lineage proof. Her phone checks authenticity back to the creator on-device and displays the artwork in her gallery.',
  },
  {
    id: 'p2p-chat',
    tag: 'ENCRYPTED CHAT',
    title: 'Sealed Messages & Inline Pay',
    source: 'End-to-End · Zero Central Custody',
    leadIn: 0.4,
    tailPad: 0.75,
    caption: 'Private peer-to-peer threads with inline transfers synced live between Desktop and Mobile.',
    narration: 'Contacts unite payments and conversation. Nova on Desktop and Maya on Mobile exchange end-to-end encrypted messages with inline transfers right inside the thread — zero central custody.',
  },
  {
    id: 'brc100-apps',
    tag: 'CONNECTED APPS',
    title: 'Approve Actions Safely',
    source: 'Local Bridge · Scoped Permissions',
    leadIn: 0.4,
    tailPad: 0.8,
    caption: 'Connect markets and games through a local bridge with clear, human-readable prompts.',
    narration: 'HandCash connects directly to markets, studios, and games with scoped permissions. Review every payment or item request in a clear, human-readable prompt while private keys remain locked inside your vault.',
  },
  {
    id: 'bnt-ipt',
    tag: 'NATIVE TOKENS',
    title: 'Open BNT & Issuer-Backed IPT',
    source: 'Holder-Only · Co-Signed · Custodian Exit',
    leadIn: 0.4,
    tailPad: 0.8,
    caption: 'Open BNT tokens and collectibles alongside compliant IPT stablecoins, verified $handles, and custodian recovery.',
    narration: 'HandCash powers two native token classes on Bitcoin. Open B N T tokens drive game economies, creator coins, and collectibles with holder-only signatures and trustless atomic swaps. Alongside them, issuer-permissioned I P T powers compliant stablecoins, regulated instruments, and verified dollar handles co-signed in real time — backed by a built-in custodian exit if an operator ever goes silent.',
  },
  {
    id: 'vault-sync-themes',
    tag: 'VAULT LINK & THEMES',
    title: 'Multi-Device Sync & Light / Dark UI',
    source: 'Private Link · Encrypted Backup · Adaptive UI',
    leadIn: 0.4,
    tailPad: 0.8,
    caption: 'Pair Desktop and Mobile across isolated accounts, keep encrypted backups, and switch Dark or Light mode.',
    narration: 'Pair Desktop and Mobile over a private vault link, holding personal and studio accounts across devices with zero double-spend conflicts. Keep encrypted history backups and switch effortlessly between crisp dark and light themes.',
  },
  {
    id: 'closing',
    tag: 'HANDCASH',
    title: 'Your Bitcoin Wallet, Everywhere',
    source: 'Desktop & Mobile · Built for Bitcoin',
    leadIn: 0.4,
    tailPad: 1.4,
    caption: 'Payments, BNT & IPT tokens, verified collectibles, sealed chat, and apps — across every device.',
    narration: 'HandCash unites everyday payments, open B N T and compliant I P T tokens, verified collectibles, encrypted messaging, and connected apps across Desktop and Mobile. Fast. Native. Self-custodial. Built for Bitcoin.',
  },
]

function writeWav(path, audio) {
  const b = Buffer.alloc(44 + audio.length * 2)
  b.write('RIFF')
  b.writeUInt32LE(b.length - 8, 4)
  b.write('WAVEfmt ', 8)
  b.writeUInt32LE(16, 16)
  b.writeUInt16LE(1, 20)
  b.writeUInt16LE(1, 22)
  b.writeUInt32LE(RATE, 24)
  b.writeUInt32LE(RATE * 2, 28)
  b.writeUInt16LE(2, 32)
  b.writeUInt16LE(16, 34)
  b.write('data', 36)
  b.writeUInt32LE(audio.length * 2, 40)
  for (let i = 0; i < audio.length; i++) {
    const v = Math.max(-1, Math.min(1, audio[i]))
    b.writeInt16LE(Math.round(v * 32767), 44 + i * 2)
  }
  writeFileSync(path, b)
}

function trimSilence(samples, threshold = 0.004) {
  let start = 0
  let end = samples.length
  while (start < end && Math.abs(samples[start]) < threshold) start++
  while (end > start && Math.abs(samples[end - 1]) < threshold) end--
  const padStart = Math.max(0, start - Math.round(RATE * 0.04))
  const padEnd = Math.min(samples.length, end + Math.round(RATE * 0.08))
  return samples.slice(padStart, padEnd)
}

function normalizePeak(samples, targetPeak = 0.88) {
  let peak = 0
  for (let i = 0; i < samples.length; i++) {
    const a = Math.abs(samples[i])
    if (a > peak) peak = a
  }
  if (peak < 1e-6) return samples
  const gain = targetPeak / peak
  const out = new Float32Array(samples.length)
  for (let i = 0; i < samples.length; i++) out[i] = samples[i] * gain
  return out
}

const alignityRequire = createRequire(join(alignity, 'package.json'))
const kokoroPath = alignityRequire.resolve('kokoro-js')
const transformers = createRequire(kokoroPath)('@huggingface/transformers')
transformers.env.cacheDir = modelsDir
transformers.env.allowRemoteModels = false
const { KokoroTTS } = alignityRequire('kokoro-js')

const MODEL = 'onnx-community/Kokoro-82M-v1.0-ONNX'
console.log(`Loading local Kokoro-82M (${voice}, speed=${speed}) from ${modelsDir}...`)
const [model, tokenizer] = await Promise.all([
  transformers.StyleTextToSpeech2Model.from_pretrained(MODEL, {
    dtype: 'q8',
    device: 'cpu',
    local_files_only: true,
    session_options: { intraOpNumThreads: 2, interOpNumThreads: 1 },
  }),
  transformers.AutoTokenizer.from_pretrained(MODEL, { local_files_only: true }),
])
const tts = new KokoroTTS(model, tokenizer)

const sceneAudio = []
const manifestScenes = []
let cursorSec = 0

for (let i = 0; i < SCENES.length; i++) {
  const sc = SCENES[i]
  const sentences = sc.narration.match(/[^.!?]+[.!?]+|[^.!?]+$/g).map((s) => s.trim()).filter(Boolean)
  const parts = []
  for (const sentence of sentences) {
    const res = await tts.generate(sentence, { voice, speed })
    if (res.sampling_rate !== RATE) {
      throw new Error(`Unexpected Kokoro sample rate ${res.sampling_rate} (expected ${RATE})`)
    }
    parts.push(trimSilence(res.audio))
    parts.push(new Float32Array(Math.round(RATE * 0.16)))
  }
  const totalLen = parts.reduce((n, p) => n + p.length, 0)
  const raw = new Float32Array(totalLen)
  let pos = 0
  for (const p of parts) {
    raw.set(p, pos)
    pos += p.length
  }
  const norm = normalizePeak(trimSilence(raw), 0.88)
  const audioSec = norm.length / RATE
  const rawDur = sc.leadIn + audioSec + sc.tailPad
  const frames = Math.ceil(rawDur * FPS)
  const duration = frames / FPS
  const wavName = `scene-${String(i + 1).padStart(2, '0')}-${sc.id}.wav`
  writeWav(join(outDir, wavName), norm)

  const rms = Math.sqrt(norm.reduce((s, v) => s + v * v, 0) / norm.length)
  if (!Number.isFinite(rms) || rms < 0.01) {
    throw new Error(`Scene ${i + 1} (${sc.id}) produced silent audio`)
  }

  sceneAudio.push({ samples: norm, startSec: cursorSec + sc.leadIn })
  manifestScenes.push({
    index: i + 1,
    id: sc.id,
    tag: sc.tag,
    title: sc.title,
    source: sc.source,
    caption: sc.caption,
    narration: sc.narration,
    wav: wavName,
    start: Number(cursorSec.toFixed(4)),
    end: Number((cursorSec + duration).toFixed(4)),
    duration: Number(duration.toFixed(4)),
    frames,
    audioStart: Number((cursorSec + sc.leadIn).toFixed(4)),
    audioEnd: Number((cursorSec + sc.leadIn + audioSec).toFixed(4)),
    audioSec: Number(audioSec.toFixed(3)),
    rms: Number(rms.toFixed(4)),
  })
  console.log(`Scene ${i + 1}/${SCENES.length} [${sc.id}]: audio=${audioSec.toFixed(2)}s, scene=${duration.toFixed(2)}s (${frames}f), rms=${rms.toFixed(3)}`)
  cursorSec += duration
}

const totalFrames = manifestScenes.reduce((n, s) => n + s.frames, 0)
const totalSec = totalFrames / FPS
const track = new Float32Array(Math.round(totalSec * RATE))
for (const item of sceneAudio) {
  const offset = Math.round(item.startSec * RATE)
  track.set(item.samples, offset)
}
const voiceoverPath = join(outDir, 'voiceover.wav')
writeWav(voiceoverPath, track)

const trackRms = Math.sqrt(track.reduce((s, v) => s + v * v, 0) / track.length)
const manifest = {
  engine: 'Kokoro-82M-v1.0-ONNX (local offline)',
  voice,
  speed,
  sampleRate: RATE,
  fps: FPS,
  totalFrames,
  totalDuration: Number(totalSec.toFixed(4)),
  voiceoverRms: Number(trackRms.toFixed(4)),
  scenes: manifestScenes,
}
const NL = String.fromCharCode(10)
writeFileSync(join(outDir, 'narration.json'), JSON.stringify(manifest, null, 2) + NL)

const mdLines = [
  '# HandCash Desktop App Promo & Demo — Script & Storyboard',
  '',
  '- **Voice:** Local Kokoro-82M-v1.0-ONNX (' + voice + ', speed ' + speed + 'x, 24 kHz mono)',
  '- **Format:** 1280x720 @ ' + FPS + ' fps, ' + totalSec.toFixed(1) + 's (' + totalFrames + ' frames)',
  '',
]
for (const s of manifestScenes) {
  mdLines.push('## Scene ' + s.index + ': ' + s.title + ' (' + s.start.toFixed(1) + 's-' + s.end.toFixed(1) + 's)')
  mdLines.push('- **Tag:** ' + s.tag + ' | **Ref:** ' + s.source)
  mdLines.push('- **Narration:** ' + s.narration)
  mdLines.push('')
}
writeFileSync(join(videoDir, 'handcash-app-promo-script.md'), mdLines.join(NL))

function assTime(sec) {
  const cs = Math.round(sec * 100)
  const h = Math.floor(cs / 360000)
  const m = Math.floor((cs % 360000) / 6000)
  const s = Math.floor((cs % 6000) / 100)
  const c = cs % 100
  return `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}.${String(c).padStart(2, '0')}`
}
const ass = [
  '[Script Info]',
  'ScriptType: v4.00+',
  'PlayResX: 1280',
  'PlayResY: 720',
  '',
  '[V4+ Styles]',
  'Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding',
  'Style: Cap,Liberation Sans,24,&H00F2F7F4,&H0057FF97,&H00080C0A,&H90060908,0,0,0,0,100,100,0,0,3,2,0,2,80,80,26,1',
  '',
  '[Events]',
  'Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text',
]
for (const s of manifestScenes) {
  ass.push(`Dialogue: 0,${assTime(s.audioStart)},${assTime(s.audioEnd)},Cap,,0,0,0,,${s.caption}`)
}
writeFileSync(join(videoDir, 'handcash-app-promo.ass'), ass.join(NL) + NL)

console.log(`Done! Total: ${totalSec.toFixed(2)}s (${totalFrames} frames), voiceover RMS=${trackRms.toFixed(3)}`)
