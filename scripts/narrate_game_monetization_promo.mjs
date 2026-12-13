#!/usr/bin/env node
// Local Kokoro-82M-v1.0-ONNX narration for the HandCash Game Monetization Mesh Trailer.
import { writeFileSync, mkdirSync, rmSync } from 'node:fs'
import { createRequire } from 'node:module'
import { homedir } from 'node:os'
import { resolve, join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const alignity = resolve(process.argv[2] ?? '/home/spider/Work/alignity')
const modelsDir = resolve(process.argv[3] ?? join(homedir(), '.config/AlignityNative/models'))
const voice = process.argv[4] ?? 'am_michael'
const speed = Number(process.argv[5] ?? '1.05')
const videoDir = join(root, 'docs/video/game-monetization-promo')
const outDir = join(videoDir, 'kokoro')
const FPS = 30
const RATE = 24000

rmSync(outDir, { recursive: true, force: true })
mkdirSync(outDir, { recursive: true })

const SCENES = [
  {
    id: 'platform-tax',
    title: 'The Platform Tax',
    leadIn: 0.35,
    tailPad: 0.65,
    caption: 'Platforms take 30% — and trap games in gem packs.',
    accentPhrase: 'take 30%',
    accentColor: 'red',
    narration: 'App stores and platforms take thirty percent of gaming — while credit card minimums force twenty-dollar gem packs, delayed payouts, and closed item markets.',
  },
  {
    id: 'open-mesh',
    title: 'Open Gaming Mesh',
    leadIn: 0.30,
    tailPad: 0.65,
    caption: 'Unbundle the middleman. One open mesh for games.',
    accentPhrase: 'One open mesh',
    accentColor: 'green',
    narration: 'Unbundle the tollbooth into an open peer-to-peer gaming mesh. Studios keep direct checkout, players own what they buy, and open markets compete on merit.',
  },
  {
    id: 'micro-checkout',
    title: 'Direct Micro-Pricing',
    leadIn: 0.30,
    tailPad: 0.65,
    caption: 'Real pricing from one cent — settled in under a second.',
    accentPhrase: 'from one cent',
    accentColor: 'green',
    narration: 'Connect a self-custodial wallet once with a player-set budget. Sell a ten-cent match entry, a two-dollar skin, or a season pass directly — instant settlement, zero chargebacks, no gem packs.',
  },
  {
    id: 'atomic-splits',
    title: 'Atomic Revenue Splits',
    leadIn: 0.30,
    tailPad: 0.65,
    caption: 'Studios, modders, and streamers — paid atomically in one second.',
    accentPhrase: 'paid atomically',
    accentColor: 'cyan',
    narration: 'Every sale splits atomically at checkout. Seventy percent to the studio, twenty-five percent to the mod creator, five percent to the streamer who brought the player — turning your community into instant distribution.',
  },
  {
    id: 'open-markets',
    title: 'Open Royalty Markets',
    leadIn: 0.30,
    tailPad: 0.70,
    caption: 'Players own and trade loot — automatic studio royalties, zero escrow.',
    accentPhrase: 'automatic studio royalties',
    accentColor: 'green',
    narration: 'Mint verified skins, passes, and capped game currencies straight to players. When players trade on any open marketplace, one atomic transaction delivers the item and pays the studio royalty automatically — with zero custodial escrow.',
  },
  {
    id: 'lockup',
    title: 'HandCash',
    leadIn: 0.35,
    tailPad: 2.00,
    caption: 'Open monetization for games. Direct to everyone.',
    accentPhrase: 'Direct to everyone.',
    accentColor: 'green',
    narration: 'Direct checkout. Atomic creator splits. Open royalty markets. HandCash. Open monetization for games — direct to everyone.',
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
  }),
  transformers.AutoTokenizer.from_pretrained(MODEL, { local_files_only: true }),
])
const tts = new KokoroTTS(model, tokenizer)

const manifestScenes = []
const chunks = []
let cursorFrames = 0

for (let i = 0; i < SCENES.length; i++) {
  const s = SCENES[i]
  const raw = await tts.generate(s.narration, { voice, speed })
  const trimmed = normalizePeak(trimSilence(raw.audio), 0.88)
  const audioSec = trimmed.length / RATE
  const totalSecRaw = s.leadIn + audioSec + s.tailPad
  const frames = Math.ceil(totalSecRaw * FPS)
  const duration = frames / FPS
  const totalSamples = Math.round(duration * RATE)
  const leadSamples = Math.round(s.leadIn * RATE)

  const padded = new Float32Array(totalSamples)
  padded.set(trimmed.subarray(0, Math.min(trimmed.length, totalSamples - leadSamples)), leadSamples)

  let sumSq = 0
  for (let k = 0; k < trimmed.length; k++) sumSq += trimmed[k] * trimmed[k]
  const rms = Math.sqrt(sumSq / Math.max(1, trimmed.length))

  const wavName = `scene-${String(i + 1).padStart(2, '0')}-${s.id}.wav`
  writeWav(join(outDir, wavName), padded)
  chunks.push(padded)

  const startSec = cursorFrames / FPS
  const endSec = (cursorFrames + frames) / FPS
  manifestScenes.push({
    index: i + 1,
    id: s.id,
    title: s.title,
    caption: s.caption,
    accentPhrase: s.accentPhrase,
    accentColor: s.accentColor,
    narration: s.narration,
    wav: wavName,
    start: Number(startSec.toFixed(4)),
    end: Number(endSec.toFixed(4)),
    duration: Number(duration.toFixed(4)),
    frames,
    audioStart: Number((startSec + s.leadIn).toFixed(4)),
    audioEnd: Number((startSec + s.leadIn + audioSec).toFixed(4)),
    audioSec: Number(audioSec.toFixed(3)),
    rms: Number(rms.toFixed(4)),
  })
  cursorFrames += frames
  console.log(
    `Scene ${i + 1}/${SCENES.length} [${s.id}]: audio=${audioSec.toFixed(2)}s, scene=${duration.toFixed(2)}s (${frames}f), rms=${rms.toFixed(3)}`
  )
}

const totalSamples = chunks.reduce((acc, c) => acc + c.length, 0)
const combined = new Float32Array(totalSamples)
let offset = 0
for (const c of chunks) {
  combined.set(c, offset)
  offset += c.length
}
writeWav(join(outDir, 'voiceover.wav'), combined)

let allSq = 0
for (let i = 0; i < combined.length; i++) allSq += combined[i] * combined[i]
const totalRms = Math.sqrt(allSq / Math.max(1, combined.length))
const totalSec = cursorFrames / FPS

const manifest = {
  engine: 'Kokoro-82M-v1.0-ONNX (local offline)',
  voice,
  speed,
  sampleRate: RATE,
  fps: FPS,
  totalFrames: cursorFrames,
  totalDuration: Number(totalSec.toFixed(4)),
  voiceoverRms: Number(totalRms.toFixed(4)),
  scenes: manifestScenes,
}
writeFileSync(join(outDir, 'narration.json'), JSON.stringify(manifest, null, 2))

function assTime(sec) {
  const h = Math.floor(sec / 3600)
  const m = Math.floor((sec % 3600) / 60)
  const s = Math.floor(sec % 60)
  const cs = Math.min(99, Math.round((sec - Math.floor(sec)) * 100))
  return `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}.${String(cs).padStart(2, '0')}`
}

const assLines = [
  '[Script Info]',
  'Title: HandCash Open Gaming Monetization Mesh Trailer',
  'ScriptType: v4.00+',
  'PlayResX: 1920',
  'PlayResY: 1080',
  '',
  '[V4+ Styles]',
  'Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding',
  'Style: Default,Liberation Sans,42,&H00F8FAFC,&H0057FF97,&H00080C10,&H8004080C,-1,0,0,0,100,100,0,0,1,2,0,2,80,80,44,1',
  '',
  '[Events]',
  'Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text',
]
for (const s of manifestScenes) {
  assLines.push(`Dialogue: 0,${assTime(s.audioStart)},${assTime(s.audioEnd)},Default,,0,0,0,,${s.caption}`)
}
writeFileSync(join(videoDir, 'game-monetization-promo.ass'), assLines.join('\n') + '\n')

const md = [
  '# HandCash Open Gaming Monetization Mesh — Script & Storyboard',
  '',
  `- **Voice:** Local Kokoro-82M-v1.0-ONNX (${voice}, speed ${speed}x, 24 kHz mono)`,
  `- **Format:** 1920x1080 @ ${FPS} fps, ${totalSec.toFixed(1)}s (${cursorFrames} frames)`,
  `- **Style:** Abstract glowing peer-to-peer mesh trailer (modeled on HandCash Open Commerce Mesh) + procedural dark-emerald electronic underscore`,
  `- **Economic Model:** See [distributed-game-monetization-model.md](distributed-game-monetization-model.md)`,
  '',
]
for (const s of manifestScenes) {
  md.push(`## Beat ${s.index} — ${s.title} (${s.start.toFixed(1)}s – ${s.end.toFixed(1)}s)`)
  md.push('')
  md.push(`> **Subtitle:** ${s.caption}`)
  md.push('')
  md.push(s.narration)
  md.push('')
}
writeFileSync(join(videoDir, 'game-monetization-promo-script.md'), md.join('\n'))

console.log(`Done! Total: ${totalSec.toFixed(2)}s (${cursorFrames} frames), voiceover RMS=${totalRms.toFixed(3)}`)
