#!/usr/bin/env node
// Local Kokoro-82M-v1.0-ONNX narration for the demonstrative HandCash BNT & IPT promo video.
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
const videoDir = join(root, 'docs/video/bnt-ipt-promo')
const outDir = join(videoDir, 'kokoro')
const FPS = 30
const RATE = 24000

rmSync(outDir, { recursive: true, force: true })
mkdirSync(outDir, { recursive: true })

const SCENES = [
  {
    id: 'two-classes',
    tag: 'ONE WALLET · TWO CLASSES',
    title: 'BNT vs IPT in Three Bytes',
    source: 'BRC-251 · BRC-253 · BRC-255',
    leadIn: 0.45,
    tailPad: 0.75,
    caption: 'One wallet, two token classes — separated in the first 3 bytes of Bitcoin script.',
    narration: 'Watch how HandCash handles tokens on Bitcoin. Two classes, never mixed. The first three bytes of the script tell the wallet everything: B N T for open, holder-only assets, and I P T for issuer-permissioned ones.',
  },
  {
    id: 'bnt-send',
    tag: 'LIVE DEMO · BNT TRANSFER',
    title: '452-Byte Holder-Only Send',
    source: 'BRC-251 · BRC-255 · No Indexer',
    leadIn: 0.4,
    tailPad: 0.75,
    caption: 'Alice sends 250 SOLAR in 452 bytes — Bob verifies directly back to deploy, with no indexer.',
    narration: 'First, a B N T transfer. Alice sends two hundred fifty Solar to Bob. One holder signature, one payment, and one change output: four hundred fifty-two bytes total. Bob verifies the chain back to deploy directly. No indexer. No permission.',
  },
  {
    id: 'ipt-countersign',
    tag: 'LIVE DEMO · IPT COUNTERSIGN',
    title: 'Peer-to-Peer Issuer Co-Sign',
    source: 'BRC-253 · BRC-246 · BRC-78',
    leadIn: 0.4,
    tailPad: 0.8,
    caption: 'Sealed P2P request -> Issuer countersigns in script -> Bob verifies offline from ~0.8 KB.',
    narration: 'Now watch an I P T stablecoin move. Alice signs her input and sends a sealed request straight to the issuer over a peer-to-peer channel. The issuer checks policy and adds its countersignature inside Bitcoin script. Without it, the transaction is invalid. Bob verifies offline from under a kilobyte, with zero history walk.',
  },
  {
    id: 'beacon-release',
    tag: 'LIVE DEMO · BUILT-IN EXIT',
    title: 'Beacon Silence & Custodian Release',
    source: 'BRC-253 §9 · beacon.ts · release.ts',
    leadIn: 0.4,
    tailPad: 0.8,
    caption: 'If an issuer goes silent for 7+ days, custodians open the release branch for solo spends.',
    narration: 'What if an I P T issuer disappears? Watch the built-in exit. Every I P T names an on-chain beacon and a custodian release path. After at least seven days of issuer silence, custodians open the release branch, and holders spend their assets on their own.',
  },
  {
    id: 'handle-ipt',
    tag: 'LIVE DEMO · HANDLES',
    title: 'Your $handle as a Supply-1 IPT',
    source: 'src/wallet/handleIpt.ts · BRC-169',
    leadIn: 0.4,
    tailPad: 0.75,
    caption: '$alice is a supply-1 iptnft — bridged from BRC-52 today, authorized by the domain certifier.',
    narration: 'Your dollar handle works the same way: a supply-one I P T item, never an open B N T. Today HandCash bridges your existing handle certificate, ready for on-chain I P T issuance with the domain certifier authorizing every transfer.',
  },
  {
    id: 'wallet-isolation',
    tag: 'LIVE DEMO · WALLET SAFETY',
    title: 'Strict Separation & BRC-42 Keys',
    source: 'BRC-251 §4 · BRC-42 · BRC-100',
    leadIn: 0.4,
    tailPad: 0.75,
    caption: 'Separate namespaces, fresh BRC-42 output keys, and auto-pay grants blocked from tokens.',
    narration: 'Inside the wallet, B N T and I P T never share balances, labels, or key namespaces. Every output derives a fresh B R C forty-two key while your identity key stays locked in the vault, and ordinary auto-pay grants can never touch your tokens.',
  },
  {
    id: 'market-swap',
    tag: 'LIVE DEMO · TRUSTLESS TRADE',
    title: 'Public Market & Direct Atomic Swap',
    source: 'BRC-254 · Zero-Custody Offers',
    leadIn: 0.4,
    tailPad: 0.75,
    caption: 'One seller signature binds asset to payout — public overlay or fee-free direct P2P swap.',
    narration: 'Trading stays trustless too. One seller signature binds the asset to its exact payout, either on a public market overlay with a bounded fee, or as a fee-free direct swap to one buyer. No marketplace holds keys, and the buyer verifies authenticity before paying.',
  },
  {
    id: 'closing',
    tag: 'HANDCASH DESKTOP',
    title: 'Two Token Classes. One Compact Script.',
    source: 'docs/bnt-ipt-delivery-plan.md',
    leadIn: 0.4,
    tailPad: 1.4,
    caption: 'Open BNT shipped today · Local IPT & $handle bridge tested · Countersign, market & step proofs next.',
    narration: 'Open B N T is live in HandCash Desktop today, with local I P T primitives and handle bridging tested and ready as countersigned mode, markets, and step proofs land. Two token classes. One compact script. Built for Bitcoin.',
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
  '# HandCash BNT & IPT Demonstrative Promo — Script & Storyboard',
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
writeFileSync(join(videoDir, 'bnt-ipt-promo-script.md'), mdLines.join(NL))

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
writeFileSync(join(videoDir, 'bnt-ipt-promo.ass'), ass.join(NL) + NL)

console.log(`Done! Total: ${totalSec.toFixed(2)}s (${totalFrames} frames), voiceover RMS=${trackRms.toFixed(3)}`)
