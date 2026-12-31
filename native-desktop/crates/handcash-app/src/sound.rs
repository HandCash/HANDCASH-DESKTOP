// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust wallet sound effects ported from `src/wallet/soundService.ts`.
//!
//! Synthesizes the exact 9 WebAudio tone patterns as cached 44.1 kHz 16-bit mono
//! WAV buffers (zero extra crate dependencies) and plays them asynchronously on a
//! single dedicated background thread so UI clicks never block or pile up.

#[cfg(all(not(test), target_os = "linux"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows", target_os = "android", target_os = "ios"))]
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, OnceLock, RwLock};
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows", target_os = "android", target_os = "ios"))]
use std::time::Duration;

const SAMPLE_RATE: u32 = 44_100;
const ATTACK_SECS: f64 = 0.015;
const ENV_FLOOR: f64 = 0.0001;
/// Soft UI ticks stack into audible mush under rapid taps (`soundService.ts`).
pub const SOFT_MIN_GAP_MS: u64 = 90;
/// Brief coalesce window so a semantic sound emitted inside the same click
/// handler (e.g. `Copy`, `Approve`, `Deny`, `Success`, `Error`) replaces the
/// default `Soft` click tick instead of layering both.
const SOFT_COALESCE_MS: u64 = 12;

/// Global mirror of `handcash.sfx.enabled` (`SFX_PREF_KEY`). Default ON — only
/// an explicit `"0"` mutes.
static SFX_ENABLED: AtomicBool = AtomicBool::new(true);
static LAST_SOFT_MS: AtomicU64 = AtomicU64::new(0);
static AUDIO_TX: OnceLock<Option<SyncSender<WalletSound>>> = OnceLock::new();
static PLATFORM_PLAYER: OnceLock<RwLock<Option<Arc<dyn Fn(WalletSound) + Send + Sync>>>> =
    OnceLock::new();

/// Register a native host audio backend (used on Android/iOS where OS CLI players do not exist).
pub fn register_platform_player(player: Arc<dyn Fn(WalletSound) + Send + Sync>) {
    let slot = PLATFORM_PLAYER.get_or_init(|| RwLock::new(None));
    if let Ok(mut guard) = slot.write() {
        *guard = Some(player);
    }
}

fn platform_player() -> Option<Arc<dyn Fn(WalletSound) + Send + Sync>> {
    PLATFORM_PLAYER
        .get()
        .and_then(|slot| slot.read().ok().and_then(|g| g.clone()))
}

#[cfg(test)]
static TEST_HOOK: OnceLock<std::sync::Mutex<Option<std::sync::Arc<dyn Fn(WalletSound) + Send + Sync>>>> =
    OnceLock::new();

#[cfg(test)]
pub(crate) static SOUND_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WalletSound {
    Success,
    Error,
    Copy,
    Connect,
    Approve,
    Deny,
    Unlock,
    Receive,
    Soft,
}

impl WalletSound {
    pub const ALL: [WalletSound; 9] = [
        Self::Success,
        Self::Error,
        Self::Copy,
        Self::Connect,
        Self::Approve,
        Self::Deny,
        Self::Unlock,
        Self::Receive,
        Self::Soft,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
            Self::Copy => "copy",
            Self::Connect => "connect",
            Self::Approve => "approve",
            Self::Deny => "deny",
            Self::Unlock => "unlock",
            Self::Receive => "receive",
            Self::Soft => "soft",
        }
    }

    fn pattern(self) -> &'static [Tone] {
        // Two-note cha-ching (payments / success)
        const SUCCESS: &[Tone] = &[
            Tone::sine(880.0, 0.0, 0.12, 0.09),
            Tone::sine(1318.5, 0.1, 0.28, 0.07),
        ];
        // Soft descending pair
        const ERROR: &[Tone] = &[
            Tone::triangle(420.0, 0.0, 0.14, 0.06),
            Tone::triangle(280.0, 0.12, 0.22, 0.05),
        ];
        // Short tick
        const COPY: &[Tone] = &[Tone::sine(1200.0, 0.0, 0.06, 0.045)];
        // Ascending allow
        const CONNECT: &[Tone] = &[
            Tone::sine(660.0, 0.0, 0.08, 0.06),
            Tone::sine(990.0, 0.08, 0.14, 0.055),
        ];
        // Crisp three-note approval resolution
        const APPROVE: &[Tone] = &[
            Tone::triangle(523.25, 0.0, 0.08, 0.055),
            Tone::sine(783.99, 0.07, 0.11, 0.06),
            Tone::sine(1046.5, 0.16, 0.2, 0.05),
        ];
        // Soft reject
        const DENY: &[Tone] = &[Tone::triangle(360.0, 0.0, 0.16, 0.05)];
        // Warm unlock
        const UNLOCK: &[Tone] = &[
            Tone::sine(523.25, 0.0, 0.1, 0.055),
            Tone::sine(659.25, 0.09, 0.12, 0.05),
            Tone::sine(783.99, 0.18, 0.18, 0.045),
        ];
        // Receive / internalize
        const RECEIVE: &[Tone] = &[
            Tone::sine(740.0, 0.0, 0.1, 0.06),
            Tone::sine(988.0, 0.09, 0.2, 0.055),
        ];
        // Subtle UI confirm
        const SOFT: &[Tone] = &[Tone::sine(880.0, 0.0, 0.08, 0.04)];

        match self {
            Self::Success => SUCCESS,
            Self::Error => ERROR,
            Self::Copy => COPY,
            Self::Connect => CONNECT,
            Self::Approve => APPROVE,
            Self::Deny => DENY,
            Self::Unlock => UNLOCK,
            Self::Receive => RECEIVE,
            Self::Soft => SOFT,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum OscillatorKind {
    Sine,
    Triangle,
}

#[derive(Clone, Copy, Debug)]
struct Tone {
    freq: f64,
    start: f64,
    duration: f64,
    gain: f64,
    kind: OscillatorKind,
}

impl Tone {
    const fn sine(freq: f64, start: f64, duration: f64, gain: f64) -> Self {
        Self {
            freq,
            start,
            duration,
            gain,
            kind: OscillatorKind::Sine,
        }
    }

    const fn triangle(freq: f64, start: f64, duration: f64, gain: f64) -> Self {
        Self {
            freq,
            start,
            duration,
            gain,
            kind: OscillatorKind::Triangle,
        }
    }
}

fn now_ms() -> u64 {
    crate::state::now_ms().max(0) as u64
}

/// Update the process-wide cached SFX toggle state.
pub fn set_sfx_enabled_global(enabled: bool) {
    SFX_ENABLED.store(enabled, Ordering::Release);
}

/// Read the process-wide cached SFX toggle state (default `true`).
pub fn is_sfx_enabled_global() -> bool {
    SFX_ENABLED.load(Ordering::Acquire)
}

#[cfg(test)]
pub(crate) fn set_test_hook(hook: Option<std::sync::Arc<dyn Fn(WalletSound) + Send + Sync>>) {
    *TEST_HOOK
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = hook;
}

/// Default click sound mapped across interactive UI controls.
#[inline]
pub fn click() {
    play(WalletSound::Soft);
}

/// Play a wallet sound effect if SFX is enabled.
pub fn play(kind: WalletSound) {
    play_inner(kind, false);
}

/// Play a wallet sound effect even while muted (e.g. preview when turning SFX on).
pub fn play_force(kind: WalletSound) {
    play_inner(kind, true);
}

fn allow_soft_now(now_ms: u64) -> bool {
    let prev = LAST_SOFT_MS.load(Ordering::Acquire);
    if prev > 0 && now_ms.saturating_sub(prev) < SOFT_MIN_GAP_MS {
        return false;
    }
    LAST_SOFT_MS.store(now_ms, Ordering::Release);
    true
}

fn play_inner(kind: WalletSound, force: bool) {
    if !force && !is_sfx_enabled_global() {
        return;
    }
    if kind == WalletSound::Soft && !force && !allow_soft_now(now_ms()) {
        return;
    }
    #[cfg(test)]
    {
        let hook = TEST_HOOK
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = hook {
            cb(kind);
        }
        return;
    }
    #[cfg(not(test))]
    {
        if let Some(tx) = audio_sender() {
            let _ = tx.try_send(kind);
        }
    }
}

#[cfg(not(test))]
fn audio_sender() -> Option<&'static SyncSender<WalletSound>> {
    AUDIO_TX
        .get_or_init(|| {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows", target_os = "android", target_os = "ios"))]
            {
                let (tx, rx) = mpsc::sync_channel::<WalletSound>(32);
                let spawned = std::thread::Builder::new()
                    .name("handcash-sfx".into())
                    .spawn(move || run_audio_worker(rx));
                match spawned {
                    Ok(_) => Some(tx),
                    Err(_) => None,
                }
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows", target_os = "android", target_os = "ios")))]
            {
                None
            }
        })
        .as_ref()
}

#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows", target_os = "android", target_os = "ios"))]
fn coalesce_soft_sound(
    rx: &mpsc::Receiver<WalletSound>,
    window: Duration,
) -> Option<WalletSound> {
    // Collapse any already-queued Soft ticks immediately and promote a queued semantic sound.
    loop {
        match rx.try_recv() {
            Ok(WalletSound::Soft) => continue,
            Ok(semantic) => return Some(semantic),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => return None,
        }
    }
    let deadline = std::time::Instant::now() + window;
    loop {
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        if rem.is_zero() {
            return Some(WalletSound::Soft);
        }
        match rx.recv_timeout(rem) {
            Ok(WalletSound::Soft) => {
                // Keep coalescing rapid duplicate soft ticks.
            }
            Ok(semantic) => return Some(semantic),
            Err(RecvTimeoutError::Timeout) => return Some(WalletSound::Soft),
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// Drop stale `Soft` ticks that queued up while the previous sound was playing,
/// returning the first queued semantic sound (if any) so it plays next.
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows", target_os = "android", target_os = "ios"))]
fn drain_stale_soft_ticks(rx: &mpsc::Receiver<WalletSound>) -> Option<WalletSound> {
    loop {
        match rx.try_recv() {
            Ok(WalletSound::Soft) => continue,
            Ok(semantic) => return Some(semantic),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return None,
        }
    }
}

#[cfg(all(not(test), any(target_os = "linux", target_os = "macos", target_os = "windows", target_os = "android", target_os = "ios")))]
fn run_audio_worker(rx: mpsc::Receiver<WalletSound>) {
    let mut carry: Option<WalletSound> = None;
    loop {
        let first = match carry.take() {
            Some(sound) => sound,
            None => match rx.recv() {
                Ok(sound) => sound,
                Err(_) => return,
            },
        };
        let chosen = if first == WalletSound::Soft {
            match coalesce_soft_sound(&rx, Duration::from_millis(SOFT_COALESCE_MS)) {
                Some(sound) => sound,
                None => return,
            }
        } else {
            first
        };
        if let Some(player) = platform_player() {
            player(chosen);
        } else {
            play_wav_on_os(chosen);
        }
        carry = drain_stale_soft_ticks(&rx);
    }
}

fn osc_sample(kind: OscillatorKind, phase: f64) -> f64 {
    let p = phase.rem_euclid(1.0);
    match kind {
        OscillatorKind::Sine => (p * std::f64::consts::TAU).sin(),
        OscillatorKind::Triangle => {
            if p < 0.25 {
                4.0 * p
            } else if p < 0.75 {
                2.0 - 4.0 * p
            } else {
                4.0 * p - 4.0
            }
        }
    }
}

/// Synthesize a 44.1 kHz 16-bit mono PCM WAV buffer for `kind`.
pub fn synthesize_wav(kind: WalletSound) -> Vec<u8> {
    synthesize_wav_with_gain(kind, 1.0)
}

/// Synthesize a 44.1 kHz 16-bit mono PCM WAV buffer for `kind` with a linear
/// `gain_scale` multiplier (clamped to `[-1.0, 1.0]` to avoid clipping).
/// Mobile hosts pass a boost so subtle desktop tones remain audible on phone speakers.
pub fn synthesize_wav_with_gain(kind: WalletSound, gain_scale: f64) -> Vec<u8> {
    let scale = gain_scale.max(0.0);
    let tones = kind.pattern();
    let total_secs = tones
        .iter()
        .map(|t| t.start + t.duration + 0.02)
        .fold(0.0_f64, f64::max);
    let total_frames = (total_secs * SAMPLE_RATE as f64).ceil() as usize;
    let mut mix = vec![0.0_f64; total_frames];

    for tone in tones {
        let start_frame = (tone.start * SAMPLE_RATE as f64).round() as usize;
        let dur_frames = (tone.duration * SAMPLE_RATE as f64).round() as usize;
        let end_frame = (start_frame + dur_frames).min(total_frames);
        let attack = ATTACK_SECS.min(tone.duration * 0.5).max(0.001);
        let decay = (tone.duration - attack).max(0.001);
        let peak = (tone.gain * scale).min(0.95).max(ENV_FLOOR);
        let tail_fade = 0.002_f64.min(tone.duration * 0.25);

        for (i, frame) in (start_frame..end_frame).enumerate() {
            let t = i as f64 / SAMPLE_RATE as f64;
            let env = if t < attack {
                ENV_FLOOR * (peak / ENV_FLOOR).powf(t / attack)
            } else {
                let u = ((t - attack) / decay).clamp(0.0, 1.0);
                peak * (ENV_FLOOR / peak).powf(u)
            };
            let rem = tone.duration - t;
            let fade = if rem < tail_fade {
                (rem / tail_fade).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let phase = tone.freq * t;
            mix[frame] += osc_sample(tone.kind, phase) * env * fade;
        }
    }

    let data_bytes = (mix.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for s in mix {
        let clamped = s.clamp(-1.0, 1.0);
        let sample = (clamped * i16::MAX as f64).round() as i16;
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

fn cached_wav_path(kind: WalletSound) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("handcash-sfx");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("hc-{}-v1.wav", kind.slug()));
    if !path.is_file() {
        let wav = synthesize_wav(kind);
        let tmp = dir.join(format!("hc-{}-v1.{}.tmp", kind.slug(), std::process::id()));
        if std::fs::write(&tmp, &wav).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        } else {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
    }
    Some(path)
}

#[cfg(all(not(test), target_os = "linux"))]
#[derive(Clone, Copy)]
enum LinuxPlayer {
    PwPlay,
    Paplay,
    Aplay,
}

#[cfg(all(not(test), target_os = "linux"))]
fn play_with_linux_player(player: LinuxPlayer, path: &Path) -> bool {
    let mut cmd = match player {
        LinuxPlayer::PwPlay => {
            let mut c = std::process::Command::new("pw-play");
            c.args(["--media-role", "Notification"]);
            c
        }
        LinuxPlayer::Paplay => std::process::Command::new("paplay"),
        LinuxPlayer::Aplay => {
            let mut c = std::process::Command::new("aplay");
            c.arg("-q");
            c
        }
    };
    cmd.arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd.status().is_ok_and(|s| s.success())
}

#[cfg(all(not(test), target_os = "linux"))]
fn play_wav_on_os(kind: WalletSound) {
    static PLAYER: OnceLock<Option<LinuxPlayer>> = OnceLock::new();
    let Some(path) = cached_wav_path(kind) else {
        return;
    };
    let mut already_played = false;
    let player = PLAYER.get_or_init(|| {
        for candidate in [LinuxPlayer::PwPlay, LinuxPlayer::Paplay, LinuxPlayer::Aplay] {
            if play_with_linux_player(candidate, &path) {
                already_played = true;
                return Some(candidate);
            }
        }
        None
    });
    if !already_played {
        if let Some(p) = *player {
            let _ = play_with_linux_player(p, &path);
        }
    }
}

#[cfg(all(not(test), target_os = "macos"))]
fn play_wav_on_os(kind: WalletSound) {
    let Some(path) = cached_wav_path(kind) else {
        return;
    };
    let _ = std::process::Command::new("afplay")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(all(not(test), target_os = "windows"))]
fn play_wav_on_os(kind: WalletSound) {
    let Some(path) = cached_wav_path(kind) else {
        return;
    };
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let escaped = path.to_string_lossy().replace('\'', "\'\'");
    let script = format!("(New-Object Media.SoundPlayer '{}').PlaySync()", escaped);
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(all(not(test), not(any(target_os = "linux", target_os = "macos", target_os = "windows"))))]
fn play_wav_on_os(_kind: WalletSound) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn synthesizes_valid_pcm_wav_for_all_nine_sounds() {
        for kind in WalletSound::ALL {
            let wav = synthesize_wav(kind);
            assert!(wav.len() > 44, "wav too short for {:?}", kind);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[12..16], b"fmt ");
            let sample_rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
            assert_eq!(sample_rate, SAMPLE_RATE);
            let data_len = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
            assert_eq!(data_len, wav.len() - 44);
            let non_zero = wav[44..]
                .chunks_exact(2)
                .any(|c| i16::from_le_bytes([c[0], c[1]]) != 0);
            assert!(non_zero, "wav should not be silent for {:?}", kind);
        }
    }

    #[test]
    fn gain_scale_boosts_mobile_wav_without_clipping() {
        let peak = |wav: &[u8]| {
            wav[44..]
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
                .max()
                .unwrap_or(0)
        };
        let base = synthesize_wav(WalletSound::Soft);
        let boosted = synthesize_wav_with_gain(WalletSound::Soft, 6.0);
        assert_eq!(base.len(), boosted.len());
        assert!(peak(&boosted) > peak(&base) * 4);
        assert!(peak(&boosted) < i16::MAX as u16);
    }

    #[test]
    fn respect_mute_force_and_soft_debounce() {
        let _lock = SOUND_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let recorded: Arc<Mutex<Vec<WalletSound>>> = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = Arc::clone(&recorded);
        set_test_hook(Some(Arc::new(move |s| {
            rec_clone.lock().unwrap_or_else(|e| e.into_inner()).push(s);
        })));

        set_sfx_enabled_global(false);
        play(WalletSound::Soft);
        play(WalletSound::Success);
        assert!(recorded.lock().unwrap().is_empty());

        play_force(WalletSound::Receive);
        assert_eq!(*recorded.lock().unwrap(), vec![WalletSound::Receive]);

        set_sfx_enabled_global(true);
        LAST_SOFT_MS.store(0, Ordering::Release);
        play(WalletSound::Soft);
        play(WalletSound::Soft); // within 90ms -> dropped
        assert_eq!(*recorded.lock().unwrap(), vec![WalletSound::Receive, WalletSound::Soft]);

        set_test_hook(None);
    }

    #[test]
    fn coalesces_queued_soft_ticks_and_preserves_semantic_sounds() {
        let (tx, rx) = mpsc::sync_channel::<WalletSound>(8);
        tx.send(WalletSound::Soft).unwrap();
        tx.send(WalletSound::Soft).unwrap();
        tx.send(WalletSound::Success).unwrap();
        assert_eq!(
            coalesce_soft_sound(&rx, Duration::from_millis(50)),
            Some(WalletSound::Success)
        );

        let (tx2, rx2) = mpsc::sync_channel::<WalletSound>(8);
        tx2.send(WalletSound::Soft).unwrap();
        tx2.send(WalletSound::Soft).unwrap();
        tx2.send(WalletSound::Copy).unwrap();
        tx2.send(WalletSound::Soft).unwrap();
        assert_eq!(drain_stale_soft_ticks(&rx2), Some(WalletSound::Copy));
        assert_eq!(drain_stale_soft_ticks(&rx2), None);
    }
}
