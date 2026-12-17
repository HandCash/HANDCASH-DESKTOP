// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Lossless port of `src/machines/pairingCodeMachine.ts`.

use crate::{HandCashChart, Snapshot, StateValue, Statechart};

#[derive(Clone, PartialEq, Eq)]
pub struct PairingAuthChallenge {
    pub secret_hex: String,
    pub approver_key: String,
    pub nonce: String,
    pub presented_proof: String,
}

impl std::fmt::Debug for PairingAuthChallenge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingAuthChallenge")
            .field("secret_hex", &"[REDACTED]")
            .field("approver_key", &self.approver_key)
            .field("nonce", &self.nonce)
            .field("presented_proof", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingOutcome {
    Ok,
    Rejected {
        ended: bool,
        attempts_left: u32,
        message: String,
    },
}

impl PairingOutcome {
    /// Build a verified [`PairingOutcome`] by cryptographically checking the
    /// HMAC-SHA256 comparison-code confirmation proof bound to `(secret, approver_key, nonce, digits)`.
    pub fn from_authenticated_proof(
        secret_hex: &str,
        approver_key: &str,
        nonce: &str,
        digits: &str,
        presented_proof: &str,
        attempts_left_before: u32,
    ) -> Self {
        if verify_pairing_confirm_proof(secret_hex, approver_key, nonce, digits, presented_proof) {
            return Self::Ok;
        }
        let remaining = attempts_left_before.saturating_sub(1);
        if remaining == 0 {
            Self::Rejected {
                ended: true,
                attempts_left: 0,
                message: "Too many wrong codes".to_string(),
            }
        } else {
            Self::Rejected {
                ended: false,
                attempts_left: remaining,
                message: format!(
                    "Not that code. {remaining} {}",
                    if remaining == 1 { "try left" } else { "tries left" }
                ),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingCodeState {
    Entering,
    Verifying,
    Sending,
    Approved,
    Ended,
}

impl PairingCodeState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Entering => "entering",
            Self::Verifying => "verifying",
            Self::Sending => "sending",
            Self::Approved => "approved",
            Self::Ended => "ended",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingCodeInput {
    pub length: usize,
    pub attempts_left: u32,
}

impl Default for PairingCodeInput {
    fn default() -> Self {
        Self {
            length: 6,
            attempts_left: 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingCodeContext {
    pub length: usize,
    pub attempts_left: u32,
    pub digits: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingCodeEvent {
    Type { value: String },
    VerifyDone { outcome: PairingOutcome },
    VerifyAuthenticated { challenge: PairingAuthChallenge },
    VerifyError { error: Option<String> },
    ApproveDone,
    ApproveError { error: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingCodeEffect {
    Verify { digits: String },
    Approve,
}

pub struct PairingCodeMachine;

impl Statechart for PairingCodeMachine {
    type State = PairingCodeState;
    type Context = PairingCodeContext;
    type Event = PairingCodeEvent;
    type Input = PairingCodeInput;

    const ID: &'static str = "pairingCode";

    fn initial(input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(
            PairingCodeState::Entering,
            PairingCodeContext {
                length: input.length,
                attempts_left: input.attempts_left,
                digits: String::new(),
                error: None,
            },
        )
    }

    fn transition(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> Snapshot<Self::State, Self::Context> {
        Self::step(snapshot, event).0
    }

    fn state_value(state: &Self::State) -> StateValue {
        StateValue::leaf(state.as_str())
    }
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn sha256_bytes(msg: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    let mut buf = Vec::with_capacity((msg.len() + 9).div_ceil(64) * 64);
    buf.extend_from_slice(msg);
    buf.push(0x80);
    while buf.len() % 64 != 56 {
        buf.push(0);
    }
    buf.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in buf.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(temp1);
            d = c; c = b; b = a; a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha256_bytes(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha256_bytes(key);
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    let mut outer = Vec::with_capacity(64 + 32);
    for &b in &k_block {
        inner.push(b ^ 0x36);
        outer.push(b ^ 0x5c);
    }
    inner.extend_from_slice(msg);
    let inner_hash = sha256_bytes(&inner);
    outer.extend_from_slice(&inner_hash);
    sha256_bytes(&outer)
}

fn decode_hex_strict(hex: &str) -> Option<Vec<u8>> {
    let s = hex.trim();
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    let nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    for pair in bytes.as_chunks::<2>().0 {
        out.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    Some(out)
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Compute the canonical HMAC-SHA256 pairing confirmation proof matching `scan_login::pairing_confirm_proof`
/// (`handcash-scan-login\nconfirm\n{approver_key_lower}\n{nonce}\n{code}`).
pub fn compute_pairing_confirm_proof(
    secret_hex: &str,
    approver_key: &str,
    nonce: &str,
    code: &str,
) -> Option<String> {
    let key = decode_hex_strict(secret_hex)?;
    if key.len() < 16 {
        return None;
    }
    let approver = approver_key.trim().to_ascii_lowercase();
    if approver.len() != 66
        || !(approver.starts_with("02") || approver.starts_with("03"))
        || !approver.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let nonce_t = nonce.trim();
    if nonce_t.len() < 16 || !nonce_t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if !is_ascii_digits(code) {
        return None;
    }
    let msg = format!("handcash-scan-login\nconfirm\n{approver}\n{nonce_t}\n{code}");
    Some(encode_hex_lower(&hmac_sha256_bytes(&key, msg.as_bytes())))
}

/// Constant-time authenticated comparison-code proof check (`HC-S43-02`, `HC-S31-04`).
pub fn verify_pairing_confirm_proof(
    secret_hex: &str,
    approver_key: &str,
    nonce: &str,
    code: &str,
    presented_proof_hex: &str,
) -> bool {
    let Some(expected) = compute_pairing_confirm_proof(secret_hex, approver_key, nonce, code) else {
        return false;
    };
    let presented = presented_proof_hex.trim().to_ascii_lowercase();
    if presented.len() != 64 {
        return false;
    }
    ct_eq_bytes(expected.as_bytes(), presented.as_bytes())
}

impl HandCashChart for PairingCodeMachine {
    const MANIFEST_ID: &'static str = "pairingCode";
    const TOP_LEVEL_STATES: &'static [&'static str] =
        &["entering", "verifying", "sending", "approved", "ended"];
    type Effect = PairingCodeEffect;

    fn is_done(state: &Self::State) -> bool {
        matches!(state, PairingCodeState::Approved | PairingCodeState::Ended)
    }

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        let mut ctx = snapshot.context.clone();
        let mut effects = Vec::new();
        let next = match (snapshot.value, event) {
            (PairingCodeState::Entering, PairingCodeEvent::Type { value }) => {
                let one_digit_more = is_ascii_digits(&value)
                    && value.len() == ctx.digits.len() + 1
                    && value.starts_with(&ctx.digits)
                    && value.len() <= ctx.length;
                let complete = one_digit_more && value.len() == ctx.length;
                let one_less =
                    value.len() + 1 == ctx.digits.len() && ctx.digits.starts_with(&value);

                if complete {
                    ctx.digits = value.clone();
                    ctx.error = None;
                    effects.push(PairingCodeEffect::Verify { digits: value });
                    PairingCodeState::Verifying
                } else if one_digit_more {
                    ctx.digits = value;
                    ctx.error = None;
                    PairingCodeState::Entering
                } else if one_less {
                    ctx.digits = value;
                    PairingCodeState::Entering
                } else {
                    return (snapshot.clone(), Vec::new());
                }
            }
            (PairingCodeState::Verifying, PairingCodeEvent::VerifyAuthenticated { challenge }) => {
                if ctx.digits.len() != ctx.length {
                    return (snapshot.clone(), Vec::new());
                }
                let outcome = PairingOutcome::from_authenticated_proof(
                    &challenge.secret_hex,
                    &challenge.approver_key,
                    &challenge.nonce,
                    &ctx.digits,
                    &challenge.presented_proof,
                    ctx.attempts_left,
                );
                match outcome {
                    PairingOutcome::Ok => {
                        effects.push(PairingCodeEffect::Approve);
                        PairingCodeState::Sending
                    }
                    PairingOutcome::Rejected {
                        ended: true,
                        message,
                        ..
                    } => {
                        ctx.attempts_left = 0;
                        ctx.error = Some(message);
                        ctx.digits.clear();
                        PairingCodeState::Ended
                    }
                    PairingOutcome::Rejected {
                        ended: false,
                        attempts_left,
                        message,
                    } => {
                        ctx.digits.clear();
                        ctx.attempts_left = attempts_left;
                        ctx.error = Some(message);
                        if attempts_left == 0 {
                            PairingCodeState::Ended
                        } else {
                            PairingCodeState::Entering
                        }
                    }
                }
            }
            (PairingCodeState::Verifying, PairingCodeEvent::VerifyDone { outcome }) => match outcome {
                PairingOutcome::Ok if ctx.digits.len() == ctx.length => {
                    effects.push(PairingCodeEffect::Approve);
                    PairingCodeState::Sending
                }
                PairingOutcome::Ok => {
                    ctx.digits.clear();
                    ctx.error = Some("Incomplete pairing code".to_string());
                    PairingCodeState::Ended
                }
                PairingOutcome::Rejected {
                    ended: true,
                    message,
                    ..
                } => {
                    ctx.attempts_left = 0;
                    ctx.error = Some(message);
                    ctx.digits.clear();
                    PairingCodeState::Ended
                }
                PairingOutcome::Rejected {
                    ended: false,
                    attempts_left,
                    message,
                } => {
                    ctx.digits.clear();
                    ctx.attempts_left = attempts_left;
                    ctx.error = Some(message);
                    if attempts_left == 0 {
                        PairingCodeState::Ended
                    } else {
                        PairingCodeState::Entering
                    }
                }
            },
            (PairingCodeState::Verifying, PairingCodeEvent::VerifyError { error }) => {
                ctx.digits.clear();
                ctx.attempts_left = ctx.attempts_left.saturating_sub(1);
                ctx.error = Some(
                    error.unwrap_or_else(|| "Could not reach the other device".to_string()),
                );
                if ctx.attempts_left == 0 {
                    PairingCodeState::Ended
                } else {
                    PairingCodeState::Entering
                }
            }
            (PairingCodeState::Sending, PairingCodeEvent::ApproveDone) => {
                PairingCodeState::Approved
            }
            (PairingCodeState::Sending, PairingCodeEvent::ApproveError { error }) => {
                ctx.error =
                    Some(error.unwrap_or_else(|| "Could not send the wallet".to_string()));
                PairingCodeState::Ended
            }
            _ => return (snapshot.clone(), Vec::new()),
        };
        (Snapshot::new(next, ctx), effects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectActor;

    fn type_all(actor: &mut EffectActor<PairingCodeMachine>, code: &str) {
        let mut prefix = String::new();
        for ch in code.chars() {
            prefix.push(ch);
            actor.send(PairingCodeEvent::Type {
                value: prefix.clone(),
            });
        }
    }

    #[test]
    fn waits_for_receiver_receipt_before_showing_approved() {
        let mut actor = EffectActor::<PairingCodeMachine>::default();
        type_all(&mut actor, "123456");
        assert_eq!(*actor.state(), PairingCodeState::Verifying);
        assert_eq!(
            actor.take_effects(),
            vec![PairingCodeEffect::Verify {
                digits: "123456".to_string()
            }]
        );
        let fx = actor.send(PairingCodeEvent::VerifyDone {
            outcome: PairingOutcome::Ok,
        });
        assert_eq!(*actor.state(), PairingCodeState::Sending);
        assert_eq!(fx, vec![PairingCodeEffect::Approve]);
        assert!(!actor.is_done());
        actor.send(PairingCodeEvent::ApproveDone);
        assert_eq!(*actor.state(), PairingCodeState::Approved);
        assert!(actor.is_done());
    }

    #[test]
    fn ignores_autofill_paste_and_any_multi_character_change() {
        let mut actor = EffectActor::<PairingCodeMachine>::default();
        for bad in ["123456", "12", "1a"] {
            actor.send(PairingCodeEvent::Type {
                value: bad.to_string(),
            });
        }
        assert_eq!(*actor.state(), PairingCodeState::Entering);
        assert_eq!(actor.context().digits, "");
        actor.send(PairingCodeEvent::Type {
            value: "1".to_string(),
        });
        for bad in ["123456", "1x"] {
            actor.send(PairingCodeEvent::Type {
                value: bad.to_string(),
            });
        }
        assert_eq!(actor.context().digits, "1");
        assert!(actor.effects().is_empty());
    }

    #[test]
    fn wrong_code_clears_field_and_shows_tries_left_without_approving() {
        let mut actor = EffectActor::<PairingCodeMachine>::default();
        type_all(&mut actor, "111111");
        actor.take_effects();
        let fx = actor.send(PairingCodeEvent::VerifyDone {
            outcome: PairingOutcome::Rejected {
                ended: false,
                attempts_left: 2,
                message: "Not that code. 2 tries left".to_string(),
            },
        });
        assert_eq!(*actor.state(), PairingCodeState::Entering);
        assert_eq!(actor.context().attempts_left, 2);
        assert_eq!(actor.context().digits, "");
        assert_eq!(
            actor.context().error.as_deref(),
            Some("Not that code. 2 tries left")
        );
        assert!(fx.is_empty());
    }

    #[test]
    fn locked_or_expired_session_ends_without_sending_the_wallet() {
        for message in ["Too many wrong codes", "The code expired"] {
            let mut actor = EffectActor::<PairingCodeMachine>::default();
            type_all(&mut actor, "222222");
            actor.take_effects();
            let fx = actor.send(PairingCodeEvent::VerifyDone {
                outcome: PairingOutcome::Rejected {
                    ended: true,
                    attempts_left: 0,
                    message: message.to_string(),
                },
            });
            assert_eq!(*actor.state(), PairingCodeState::Ended);
            assert!(actor.is_done());
            assert_eq!(actor.context().error.as_deref(), Some(message));
            assert!(fx.is_empty());
        }
    }

    #[test]
    fn failed_send_ends_with_the_reason_and_never_reaches_approved() {
        let mut actor = EffectActor::<PairingCodeMachine>::default();
        type_all(&mut actor, "333333");
        actor.send(PairingCodeEvent::VerifyDone {
            outcome: PairingOutcome::Ok,
        });
        actor.send(PairingCodeEvent::ApproveError {
            error: Some("Could not reach Mac".to_string()),
        });
        assert_eq!(*actor.state(), PairingCodeState::Ended);
        assert_eq!(actor.context().error.as_deref(), Some("Could not reach Mac"));
    }

    #[test]
    fn input_is_ignored_while_checking() {
        let mut actor = EffectActor::<PairingCodeMachine>::default();
        type_all(&mut actor, "444444");
        assert_eq!(*actor.state(), PairingCodeState::Verifying);
        actor.send(PairingCodeEvent::Type {
            value: "4".to_string(),
        });
        assert_eq!(actor.context().digits, "444444");
        actor.send(PairingCodeEvent::VerifyDone {
            outcome: PairingOutcome::Rejected {
                ended: false,
                attempts_left: 1,
                message: "no".to_string(),
            },
        });
        assert_eq!(*actor.state(), PairingCodeState::Entering);
    }

    #[test]
    fn authenticated_comparison_code_proof_accepts_valid_and_rejects_forged() {
        let secret = "11".repeat(32);
        let approver = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let nonce = "aabbccddeeff00112233445566778899";
        let good_proof = compute_pairing_confirm_proof(&secret, approver, nonce, "654321").unwrap();
        assert!(verify_pairing_confirm_proof(&secret, approver, nonce, "654321", &good_proof));
        assert!(!verify_pairing_confirm_proof(&secret, approver, nonce, "654320", &good_proof));
        assert!(!verify_pairing_confirm_proof(&"22".repeat(32), approver, nonce, "654321", &good_proof));
        assert!(!verify_pairing_confirm_proof(&secret, approver, "00000000000000000000000000000000", "654321", &good_proof));

        // Machine rejects forged proofs and ends after 3 failed attempts.
        let mut actor = EffectActor::<PairingCodeMachine>::default();
        for attempt in 0..3 {
            type_all(&mut actor, "111111");
            actor.take_effects();
            let fx = actor.send(PairingCodeEvent::VerifyAuthenticated {
                challenge: PairingAuthChallenge {
                    secret_hex: secret.clone(),
                    approver_key: approver.to_string(),
                    nonce: nonce.to_string(),
                    presented_proof: good_proof.clone(),
                },
            });
            assert!(fx.is_empty());
            if attempt < 2 {
                assert_eq!(*actor.state(), PairingCodeState::Entering);
            } else {
                assert_eq!(*actor.state(), PairingCodeState::Ended);
                assert_eq!(actor.context().attempts_left, 0);
            }
        }

        // Valid authenticated proof transitions directly to Sending and emits Approve.
        let mut ok_actor = EffectActor::<PairingCodeMachine>::default();
        type_all(&mut ok_actor, "654321");
        ok_actor.take_effects();
        let fx = ok_actor.send(PairingCodeEvent::VerifyAuthenticated {
            challenge: PairingAuthChallenge {
                secret_hex: secret,
                approver_key: approver.to_string(),
                nonce: nonce.to_string(),
                presented_proof: good_proof,
            },
        });
        assert_eq!(*ok_actor.state(), PairingCodeState::Sending);
        assert_eq!(fx, vec![PairingCodeEffect::Approve]);
    }

    #[test]
    fn verify_errors_decrement_attempts_and_end_session() {
        let mut actor = EffectActor::<PairingCodeMachine>::default();
        for i in 0..3 {
            type_all(&mut actor, "999999");
            actor.take_effects();
            actor.send(PairingCodeEvent::VerifyError { error: Some("timeout".into()) });
            if i < 2 {
                assert_eq!(*actor.state(), PairingCodeState::Entering);
            } else {
                assert_eq!(*actor.state(), PairingCodeState::Ended);
            }
        }
    }
}
