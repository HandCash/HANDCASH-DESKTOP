//! Coupled UI sound player for `aeon-dioxus`.
//!
//! - On Web (WASM) and macOS/Windows desktop, synthesizes presets via Web Audio
//!   (`dioxus_document::eval`) matching `@aeon-ui/core`.
//! - On Linux desktop/native, synthesizes the exact same presets in pure Rust via
//!   [`aeon_core::sound::render_sound_pcm`] and mixes them off-thread onto a single auto-idling
//!   PipeWire/PulseAudio (`pw-cat`/`paplay`) stream, avoiding WebKitGTK's GStreamer main-thread
//!   `AudioContext` deadlock while preserving the crisp 4 ms mallet attack.
//! - Under SSR or outside a live Dioxus runtime, safely no-ops.
//!
//! Silent until an app calls [`configure_sounds`] with `enabled: true`.

use aeon_core::sound::{SoundName, SoundSettings};
use std::sync::RwLock;

static SETTINGS: RwLock<SoundSettings> = RwLock::new(SoundSettings {
    enabled: false,
    volume: 0.5,
});

/// Returns the current shared UI sound settings.
pub fn sound_settings() -> SoundSettings {
    *SETTINGS.read().unwrap_or_else(|e| e.into_inner())
}

/// Update the shared UI sound settings (volume is clamped to `0.0..=1.0`).
pub fn configure_sounds(settings: SoundSettings) {
    let clamped = settings.clamped();
    *SETTINGS.write().unwrap_or_else(|e| e.into_inner()) = clamped;
    #[cfg(not(all(target_os = "linux", not(target_arch = "wasm32"))))]
    if dioxus::core::Runtime::try_current().is_some() {
        let enabled = clamped.enabled;
        let volume = f64::from(clamped.volume);
        dioxus::prelude::spawn(async move {
            let eval = dioxus_document::eval(CONFIGURE_JS);
            let _ = eval.send((enabled, volume));
        });
    }
}

/// Play a named Aeon UI sound through the shared player.
/// A no-op while sounds are disabled, volume is 0, or outside a live Web/Desktop runtime.
pub fn play_sound(name: SoundName) {
    let cfg = sound_settings();
    if !cfg.enabled || cfg.volume == 0.0 {
        return;
    }
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    {
        linux_native::play(name, cfg.volume);
    }
    #[cfg(not(all(target_os = "linux", not(target_arch = "wasm32"))))]
    {
        web_audio::play(name, cfg.volume);
    }
}

#[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
mod linux_native {
    use aeon_core::sound::{
        render_sound_pcm, SoundName, SOUND_REPEAT_GAP_SECS, SOUND_SAMPLE_RATE,
    };
    use std::collections::HashMap;
    use std::io::Write;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const CHUNK_FRAMES: usize = 480; // 10 ms @ 48 kHz
    const PREROLL_FRAMES: usize = 4_800; // 100 ms silence so PipeWire fills its default node buffer before attack
    const IDLE_CLOSE: Duration = Duration::from_millis(2_500);
    const FAIL_COOLDOWN: Duration = Duration::from_secs(15);
    const MAX_VOICES: usize = 16;
    const MAX_TICK_LAG: Duration = Duration::from_millis(150);

    pub(super) fn advance_next_tick(prev: Instant, chunk_dur: Duration, now: Instant) -> Instant {
        let next = prev + chunk_dur;
        if now.saturating_duration_since(next) > MAX_TICK_LAG {
            now
        } else {
            next
        }
    }

    pub(super) struct Voice {
        pub(super) samples: Vec<i16>,
        pub(super) pos: usize,
    }

    struct AudioStream {
        child: Child,
        stdin: ChildStdin,
    }

    impl AudioStream {
        fn close(mut self) -> bool {
            drop(self.stdin);
            self.child.wait().is_ok_and(|s| s.success())
        }
    }

    fn last_played() -> &'static Mutex<HashMap<SoundName, Instant>> {
        static MAP: OnceLock<Mutex<HashMap<SoundName, Instant>>> = OnceLock::new();
        MAP.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn mixer_tx() -> &'static Sender<(SoundName, f32)> {
        static TX: OnceLock<Sender<(SoundName, f32)>> = OnceLock::new();
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            let _ = std::thread::Builder::new()
                .name("aeon-sound-mixer".into())
                .spawn(move || mixer_loop(rx));
            tx
        })
    }

    pub fn play(name: SoundName, volume: f32) {
        let now = Instant::now();
        let repeat_gap = Duration::from_secs_f64(SOUND_REPEAT_GAP_SECS);
        {
            let mut map = last_played().lock().unwrap_or_else(|e| e.into_inner());
            if map
                .get(&name)
                .is_some_and(|prev| now.duration_since(*prev) < repeat_gap)
            {
                return;
            }
            map.insert(name, now);
        }
        let _ = mixer_tx().send((name, volume));
    }

    fn spawn_stream() -> Option<AudioStream> {
        let rate = SOUND_SAMPLE_RATE.to_string();
        let mut child = Command::new("pw-cat")
            .args([
                "-p",
                "--raw",
                "--rate",
                &rate,
                "--channels",
                "1",
                "--format",
                "s16",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .or_else(|_| {
                Command::new("paplay")
                    .args([
                        "--raw",
                        &format!("--rate={rate}"),
                        "--channels=1",
                        "--format=s16le",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
            })
            .ok()?;
        let stdin = child.stdin.take()?;
        Some(AudioStream { child, stdin })
    }

    pub(super) fn mix_voices_chunk(voices: &mut Vec<Voice>, frames: usize, out: &mut Vec<u8>) {
        out.clear();
        out.reserve(frames * 2);
        for _ in 0..frames {
            let mut acc: i32 = 0;
            for v in voices.iter_mut() {
                if v.pos < v.samples.len() {
                    acc += i32::from(v.samples[v.pos]);
                    v.pos += 1;
                }
            }
            let clamped = acc.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            out.extend_from_slice(&clamped.to_le_bytes());
        }
        voices.retain(|v| v.pos < v.samples.len());
    }

    fn push_voice(voices: &mut Vec<Voice>, name: SoundName, volume: f32) {
        let samples = render_sound_pcm(name, volume, SOUND_SAMPLE_RATE);
        if samples.is_empty() {
            return;
        }
        if voices.len() >= MAX_VOICES {
            voices.remove(0);
        }
        voices.push(Voice { samples, pos: 0 });
    }

    fn mixer_loop(rx: Receiver<(SoundName, f32)>) {
        let chunk_dur = Duration::from_millis(10);
        let preroll = vec![0u8; PREROLL_FRAMES * 2];
        let silence_chunk = vec![0u8; CHUNK_FRAMES * 2];
        let mut failed_at: Option<Instant> = None;

        while let Ok((first_name, first_vol)) = rx.recv() {
            if failed_at.is_some_and(|at| at.elapsed() < FAIL_COOLDOWN) {
                continue;
            }
            let mut voices: Vec<Voice> = Vec::new();
            push_voice(&mut voices, first_name, first_vol);
            while let Ok((name, vol)) = rx.try_recv() {
                push_voice(&mut voices, name, vol);
            }
            if voices.is_empty() {
                continue;
            }

            let Some(mut stream) = spawn_stream() else {
                failed_at = Some(Instant::now());
                continue;
            };
            if stream.stdin.write_all(&preroll).is_err() {
                let _ = stream.close();
                failed_at = Some(Instant::now());
                continue;
            }
            failed_at = None;

            let mut idle_since: Option<Instant> = None;
            let mut next_tick = Instant::now();
            let mut pcm_buf = Vec::with_capacity(CHUNK_FRAMES * 2);

            loop {
                // Drain any newly requested UI sounds immediately for polyphonic mixing.
                while let Ok((name, vol)) = rx.try_recv() {
                    push_voice(&mut voices, name, vol);
                    idle_since = None;
                }

                if voices.is_empty() {
                    let since = *idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= IDLE_CLOSE {
                        let ok = stream.close();
                        if !ok {
                            failed_at = Some(Instant::now());
                        }
                        break;
                    }
                    let wait = next_tick.saturating_duration_since(Instant::now());
                    match rx.recv_timeout(wait.max(Duration::from_millis(2))) {
                        Ok((name, vol)) => {
                            push_voice(&mut voices, name, vol);
                            idle_since = None;
                            continue;
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => {
                            let _ = stream.close();
                            return;
                        }
                    }
                    if stream.stdin.write_all(&silence_chunk).is_err() {
                        let _ = stream.close();
                        failed_at = Some(Instant::now());
                        break;
                    }
                    next_tick = advance_next_tick(next_tick, chunk_dur, Instant::now());
                    continue;
                }

                mix_voices_chunk(&mut voices, CHUNK_FRAMES, &mut pcm_buf);
                if stream.stdin.write_all(&pcm_buf).is_err() {
                    let _ = stream.close();
                    failed_at = Some(Instant::now());
                    break;
                }
                next_tick = advance_next_tick(next_tick, chunk_dur, Instant::now());
                if let Some(sleep_for) = next_tick.checked_duration_since(Instant::now()) {
                    if sleep_for > Duration::from_millis(1) {
                        match rx.recv_timeout(sleep_for) {
                            Ok((name, vol)) => {
                                push_voice(&mut voices, name, vol);
                                idle_since = None;
                            }
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => {
                                let _ = stream.close();
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(not(all(target_os = "linux", not(target_arch = "wasm32"))))]
mod web_audio {
    use aeon_core::sound::{
        sound_presets, SoundName, Tone, SOUND_ATTACK_SECS, SOUND_FLOOR, SOUND_LOWPASS_HZ,
        SOUND_REPEAT_GAP_SECS,
    };

    type TonePayload = (f64, Option<f64>, f64, f64, &'static str, f64);

    pub fn play(name: SoundName, volume: f32) {
        let tones: Vec<TonePayload> = sound_presets(name)
            .into_iter()
            .map(|t: Tone| (t.freq, t.to, t.at, t.duration, t.kind.as_str(), t.gain))
            .collect();
        let sound_key = name.as_str().to_string();
        let volume = f64::from(volume);
        dioxus::prelude::spawn(async move {
            let eval = dioxus_document::eval(PLAY_JS);
            let _ = eval.send((
                sound_key,
                volume,
                tones,
                SOUND_ATTACK_SECS,
                SOUND_LOWPASS_HZ,
                SOUND_FLOOR,
                SOUND_REPEAT_GAP_SECS,
            ));
        });
    }

    const PLAY_JS: &str = r#"
const [name, volume, tones, attack, lowpassHz, floor, repeatGap] = await dioxus.recv();
if (typeof window === 'undefined') return;
if (!volume || !Array.isArray(tones) || !tones.length) return;
try {
    if (!window.__aeonSoundState) {
        const Ctx = window.AudioContext || window.webkitAudioContext;
        if (!Ctx) return;
        const ac = new Ctx();
        const filter = ac.createBiquadFilter();
        filter.type = 'lowpass';
        filter.frequency.value = lowpassHz;
        filter.connect(ac.destination);
        if (ac.state === 'suspended') {
            const resume = () => {
                ac.resume().catch(() => {});
                window.removeEventListener('pointerdown', resume, true);
                window.removeEventListener('keydown', resume, true);
            };
            window.addEventListener('pointerdown', resume, true);
            window.addEventListener('keydown', resume, true);
        }
        window.__aeonSoundState = { ac, output: filter, lastPlayed: new Map() };
    }
    const state = window.__aeonSoundState;
    const ac = state.ac;
    if (!ac || !state.output || ac.state === 'closed') return;
    if (ac.state === 'suspended') ac.resume().catch(() => {});
    const now = ac.currentTime;
    const prev = state.lastPlayed.get(name);
    if (prev !== undefined && now - prev < repeatGap) return;
    state.lastPlayed.set(name, now);
    for (const [freq, to, at, duration, kind, gainVal] of tones) {
        const start = now + at;
        const end = start + duration;
        const osc = ac.createOscillator();
        const g = ac.createGain();
        osc.type = kind || 'sine';
        osc.frequency.setValueAtTime(freq, start);
        if (to !== null && to !== undefined) {
            osc.frequency.exponentialRampToValueAtTime(to, end);
        }
        g.gain.setValueAtTime(floor, start);
        g.gain.linearRampToValueAtTime(Math.max(floor, gainVal * volume), start + attack);
        g.gain.exponentialRampToValueAtTime(floor, end);
        osc.connect(g);
        g.connect(state.output);
        osc.start(start);
        osc.stop(end + 0.02);
    }
} catch (_) {}
"#;
}

#[cfg(not(all(target_os = "linux", not(target_arch = "wasm32"))))]
const CONFIGURE_JS: &str = r#"
const [enabled, volume] = await dioxus.recv();
if (typeof window === 'undefined') return;
window.__aeonSoundCfg = { enabled: !!enabled, volume: Number.isFinite(volume) ? Math.min(1, Math.max(0, volume)) : 0 };
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configure_and_play_work_safely_outside_runtime() {
        let orig = sound_settings();
        configure_sounds(SoundSettings {
            enabled: true,
            volume: 1.5,
        });
        assert_eq!(
            sound_settings(),
            SoundSettings {
                enabled: true,
                volume: 1.0,
            }
        );
        // Should be a safe no-op without a Dioxus runtime.
        play_sound(SoundName::Tap);
        configure_sounds(orig);
    }

    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    #[test]
    fn native_mixer_blends_overlapping_voices_and_clamps() {
        let mut voices = vec![
            linux_native::Voice {
                samples: vec![20_000, 1000],
                pos: 0,
            },
            linux_native::Voice {
                samples: vec![20_000, -500, 300],
                pos: 0,
            },
        ];
        let mut bytes = Vec::new();
        linux_native::mix_voices_chunk(&mut voices, 2, &mut bytes);
        assert_eq!(bytes.len(), 4);
        let s0 = i16::from_le_bytes([bytes[0], bytes[1]]);
        let s1 = i16::from_le_bytes([bytes[2], bytes[3]]);
        assert_eq!(s0, i16::MAX);
        assert_eq!(s1, 500);
        assert_eq!(voices.len(), 1);
        assert_eq!(voices[0].pos, 2);
    }

    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    #[test]
    fn advance_next_tick_catches_up_small_jitter_and_resyncs_stalls() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let chunk = Duration::from_millis(10);
        // Small oversleep (25ms) keeps ideal cadence so PipeWire buffer refills.
        let slight_lag = start + Duration::from_millis(25);
        assert_eq!(linux_native::advance_next_tick(start, chunk, slight_lag), start + chunk);
        // Genuine stall (>150ms) resyncs to now instead of bursting.
        let big_stall = start + Duration::from_millis(300);
        assert_eq!(linux_native::advance_next_tick(start, chunk, big_stall), big_stall);
    }
}
