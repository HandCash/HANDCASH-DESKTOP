// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Standard RFC 7748 X25519 + RFC 5869 HKDF-SHA-256 + AES-256-GCM sealing and
//! HKDF-HMAC-SHA-256 authentication for HandCash internal protocols
//! (LAN device peer sync, account handover, vault sync, internal peer envelopes).
//!
//! Replaces BRC-2 (`V2C * P2S`) in HandCash-controlled internal protocols with
//! standard single ephemeral-static Diffie-Hellman (RFC 7748 / RFC 5869) while
//! keeping zero extra crate dependencies.

use crate::encoding::{hkdf_sha256_32, hmac_sha256};
use crate::keys::SecretKeyBytes;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use rand::RngCore;
use std::fmt;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub const X25519_SEAL_MAGIC: [u8; 4] = *b"HCX1";
pub const DEVICE_PEER_SEAL_MAGIC: [u8; 4] = *b"HDP2";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const X25519_IDENTITY_INFO: &[u8] = b"handcash-x25519-identity-v1";
const X25519_SEAL_INFO_PREFIX: &[u8] = b"handcash-x25519-seal-v1:";
const DEVICE_PEER_AUTH_INFO: &[u8] = b"handcash-device-peer-auth-v2";
const DEVICE_PEER_SEAL_INFO: &[u8] = b"handcash-device-peer-seal-v2";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealError {
    Malformed,
    LowOrderPoint,
    AuthenticationFailed,
}

impl fmt::Display for SealError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => write!(f, "malformed sealed payload"),
            Self::LowOrderPoint => write!(f, "X25519 rejected low-order public key"),
            Self::AuthenticationFailed => write!(f, "authenticated decryption failed"),
        }
    }
}

impl std::error::Error for SealError {}

// ─── Constant-time RFC 7748 X25519 over GF(2^255 - 19) ──────────────────────

type Fe = [i64; 16];

const FE_ZERO: Fe = [0; 16];
const FE_ONE: Fe = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const FE_A24: Fe = [0xdb41, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]; // 121665
const X25519_BASEPOINT: [u8; 32] = [
    9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

#[inline]
fn car25519(o: &mut Fe) {
    for i in 0..16 {
        o[i] += 1 << 16;
        let c = o[i] >> 16;
        if i < 15 {
            o[i + 1] += c - 1;
        } else {
            o[0] += 38 * (c - 1);
        }
        o[i] -= c << 16;
    }
}

#[inline]
fn sel25519(p: &mut Fe, q: &mut Fe, b: i64) {
    let c = !(b - 1);
    for i in 0..16 {
        let t = c & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

fn pack25519(n: &Fe) -> [u8; 32] {
    let mut t = *n;
    car25519(&mut t);
    car25519(&mut t);
    car25519(&mut t);
    for _ in 0..2 {
        let mut m = FE_ZERO;
        m[0] = t[0] - 0xffed;
        for i in 1..15 {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        let b = (m[15] >> 16) & 1;
        m[14] &= 0xffff;
        sel25519(&mut t, &mut m, 1 - b);
    }
    let mut out = [0u8; 32];
    for i in 0..16 {
        out[2 * i] = (t[i] & 0xff) as u8;
        out[2 * i + 1] = ((t[i] >> 8) & 0xff) as u8;
    }
    out
}

fn unpack25519(n: &[u8; 32]) -> Fe {
    let mut o = FE_ZERO;
    for i in 0..16 {
        o[i] = (n[2 * i] as i64) + ((n[2 * i + 1] as i64) << 8);
    }
    o[15] &= 0x7fff;
    o
}

#[inline]
fn fe_add(a: &Fe, b: &Fe) -> Fe {
    let mut o = FE_ZERO;
    for i in 0..16 {
        o[i] = a[i] + b[i];
    }
    o
}

#[inline]
fn fe_sub(a: &Fe, b: &Fe) -> Fe {
    let mut o = FE_ZERO;
    for i in 0..16 {
        o[i] = a[i] - b[i];
    }
    o
}

fn fe_mul(a: &Fe, b: &Fe) -> Fe {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut o = FE_ZERO;
    o.copy_from_slice(&t[0..16]);
    car25519(&mut o);
    car25519(&mut o);
    o
}

#[inline]
fn fe_sq(a: &Fe) -> Fe {
    fe_mul(a, a)
}

fn fe_inv(i: &Fe) -> Fe {
    let mut c = *i;
    for a in (0..=253).rev() {
        c = fe_sq(&c);
        if a != 2 && a != 4 {
            c = fe_mul(&c, i);
        }
    }
    c
}

/// RFC 7748 Section 5 X25519 scalar multiplication `k * u`.
pub fn x25519_scalar_mult(scalar: &[u8; 32], u_coord: &[u8; 32]) -> [u8; 32] {
    let mut k = Zeroizing::new(*scalar);
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;

    let x_1 = unpack25519(u_coord);
    let mut x_2 = FE_ONE;
    let mut z_2 = FE_ZERO;
    let mut x_3 = x_1;
    let mut z_3 = FE_ONE;
    let mut swap: i64 = 0;

    for t in (0..255).rev() {
        let k_t = ((k[t >> 3] >> (t & 7)) & 1) as i64;
        swap ^= k_t;
        sel25519(&mut x_2, &mut x_3, swap);
        sel25519(&mut z_2, &mut z_3, swap);
        swap = k_t;

        let a = fe_add(&x_2, &z_2);
        let aa = fe_sq(&a);
        let b = fe_sub(&x_2, &z_2);
        let bb = fe_sq(&b);
        let e = fe_sub(&aa, &bb);
        let c = fe_add(&x_3, &z_3);
        let d = fe_sub(&x_3, &z_3);
        let da = fe_mul(&d, &a);
        let cb = fe_mul(&c, &b);
        x_3 = fe_sq(&fe_add(&da, &cb));
        z_3 = fe_mul(&x_1, &fe_sq(&fe_sub(&da, &cb)));
        x_2 = fe_mul(&aa, &bb);
        z_2 = fe_mul(&e, &fe_add(&aa, &fe_mul(&FE_A24, &e)));
    }
    sel25519(&mut x_2, &mut x_3, swap);
    sel25519(&mut z_2, &mut z_3, swap);

    let res = fe_mul(&x_2, &fe_inv(&z_2));
    pack25519(&res)
}

/// Derive the 32-byte X25519 public key from a 32-byte secret key.
pub fn x25519_public_key(secret: &[u8; 32]) -> [u8; 32] {
    x25519_scalar_mult(secret, &X25519_BASEPOINT)
}

/// Compute an RFC 7748 X25519 shared secret, failing closed on all-zero low-order outputs.
pub fn x25519_diffie_hellman(
    secret: &[u8; 32],
    peer_public: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, SealError> {
    let shared = Zeroizing::new(x25519_scalar_mult(secret, peer_public));
    let mut acc = 0u8;
    for &b in shared.iter() {
        acc |= b;
    }
    if acc == 0 {
        return Err(SealError::LowOrderPoint);
    }
    Ok(shared)
}

/// Deterministic X25519 static keypair derived via HKDF-SHA-256 from an account root key.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct X25519StaticKeyPair {
    secret: [u8; 32],
    public: [u8; 32],
}

impl X25519StaticKeyPair {
    /// Derive the account's deterministic X25519 static keypair from its 32-byte root key.
    pub fn from_account_root(root: &SecretKeyBytes) -> Self {
        let secret = hkdf_sha256_32(None, root.as_bytes(), X25519_IDENTITY_INFO);
        let public = x25519_public_key(&secret);
        Self { secret, public }
    }

    pub fn from_secret_bytes(secret: [u8; 32]) -> Self {
        let public = x25519_public_key(&secret);
        Self { secret, public }
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.public
    }

    pub fn secret_key(&self) -> &[u8; 32] {
        &self.secret
    }
}

fn x25519_aead_key(
    shared: &[u8; 32],
    eph_pub: &[u8; 32],
    recipient_pub: &[u8; 32],
    context: &[u8],
) -> Zeroizing<[u8; 32]> {
    let mut salt = [0u8; 64];
    salt[0..32].copy_from_slice(eph_pub);
    salt[32..64].copy_from_slice(recipient_pub);
    let mut info = Vec::with_capacity(X25519_SEAL_INFO_PREFIX.len() + context.len());
    info.extend_from_slice(X25519_SEAL_INFO_PREFIX);
    info.extend_from_slice(context);
    Zeroizing::new(hkdf_sha256_32(Some(&salt), shared, &info))
}

fn x25519_aad(eph_pub: &[u8; 32], recipient_pub: &[u8; 32], context: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(X25519_SEAL_MAGIC.len() + 64 + context.len());
    aad.extend_from_slice(&X25519_SEAL_MAGIC);
    aad.extend_from_slice(eph_pub);
    aad.extend_from_slice(recipient_pub);
    aad.extend_from_slice(context);
    aad
}

/// Seal `plaintext` to `recipient_x25519_pub` using ephemeral-static X25519 + HKDF-SHA-256 + AES-256-GCM.
/// Wire format: `HCX1 (4) || eph_pub (32) || nonce (12) || ciphertext || tag (16)`.
pub fn seal_x25519(
    recipient_x25519_pub: &[u8; 32],
    context: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, SealError> {
    let mut eph_secret = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(&mut *eph_secret);
    let eph_pub = x25519_public_key(&eph_secret);
    let shared = x25519_diffie_hellman(&eph_secret, recipient_x25519_pub)?;
    let aead_key = x25519_aead_key(&shared, &eph_pub, recipient_x25519_pub, context);

    let mut nonce = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let aad = x25519_aad(&eph_pub, recipient_x25519_pub, context);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&*aead_key));
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| SealError::AuthenticationFailed)?;

    let mut out = Vec::with_capacity(X25519_SEAL_MAGIC.len() + 32 + NONCE_LEN + ct.len());
    out.extend_from_slice(&X25519_SEAL_MAGIC);
    out.extend_from_slice(&eph_pub);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Open an `HCX1` ephemeral-static X25519 + HKDF-SHA-256 + AES-256-GCM envelope.
pub fn open_x25519(
    recipient: &X25519StaticKeyPair,
    context: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>, SealError> {
    if sealed.len() < X25519_SEAL_MAGIC.len() + 32 + NONCE_LEN + TAG_LEN {
        return Err(SealError::Malformed);
    }
    if sealed[0..4] != X25519_SEAL_MAGIC {
        return Err(SealError::Malformed);
    }
    let mut eph_pub = [0u8; 32];
    eph_pub.copy_from_slice(&sealed[4..36]);
    let nonce = &sealed[36..36 + NONCE_LEN];
    let ct = &sealed[36 + NONCE_LEN..];

    let recipient_pub = recipient.public_key();
    let shared = x25519_diffie_hellman(recipient.secret_key(), &eph_pub)?;
    let aead_key = x25519_aead_key(&shared, &eph_pub, &recipient_pub, context);
    let aad = x25519_aad(&eph_pub, &recipient_pub, context);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&*aead_key));
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ct,
                aad: &aad,
            },
        )
        .map_err(|_| SealError::AuthenticationFailed)
}

/// Seal `plaintext` to the account itself via ephemeral-static X25519 + HKDF-SHA-256 + AES-256-GCM.
pub fn seal_to_self_x25519(
    root: &SecretKeyBytes,
    context: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, SealError> {
    let kp = X25519StaticKeyPair::from_account_root(root);
    seal_x25519(&kp.public_key(), context, plaintext)
}

/// Open an `HCX1` self-sealed envelope using the account root key.
pub fn open_from_self_x25519(
    root: &SecretKeyBytes,
    context: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>, SealError> {
    let kp = X25519StaticKeyPair::from_account_root(root);
    open_x25519(&kp, context, sealed)
}

// ─── HKDF-SHA-256 + HMAC-SHA-256 / AES-256-GCM for LAN Device Peer Sync ─────

/// Compute an HKDF-derived HMAC-SHA-256 authentication tag for LAN device-peer requests
/// (zero BRC-2 `V2C * P2S`).
pub fn device_peer_auth_hmac(root: &SecretKeyBytes, data: &[u8]) -> [u8; 32] {
    let key = Zeroizing::new(hkdf_sha256_32(None, root.as_bytes(), DEVICE_PEER_AUTH_INFO));
    hmac_sha256(&*key, data)
}

/// Constant-time verify of [`device_peer_auth_hmac`].
pub fn verify_device_peer_auth_hmac(root: &SecretKeyBytes, data: &[u8], expected: &[u8]) -> bool {
    if expected.len() != 32 {
        return false;
    }
    let actual = device_peer_auth_hmac(root, data);
    let mut diff = 0u8;
    for (a, b) in actual.iter().zip(expected.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Seal a LAN device-peer payload bound to `request_nonce` using HKDF-SHA-256 + AES-256-GCM
/// (`HDP2 (4) || iv (12) || ciphertext || tag (16)`).
pub fn seal_device_peer_v2(
    root: &SecretKeyBytes,
    request_nonce: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>, SealError> {
    let key = Zeroizing::new(hkdf_sha256_32(
        Some(request_nonce.as_bytes()),
        root.as_bytes(),
        DEVICE_PEER_SEAL_INFO,
    ));
    let mut iv = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let mut aad = Vec::with_capacity(DEVICE_PEER_SEAL_MAGIC.len() + request_nonce.len());
    aad.extend_from_slice(&DEVICE_PEER_SEAL_MAGIC);
    aad.extend_from_slice(request_nonce.as_bytes());
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&*key));
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| SealError::AuthenticationFailed)?;
    let mut out = Vec::with_capacity(DEVICE_PEER_SEAL_MAGIC.len() + NONCE_LEN + ct.len());
    out.extend_from_slice(&DEVICE_PEER_SEAL_MAGIC);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Open an `HDP2` LAN device-peer payload bound to `request_nonce`.
pub fn open_device_peer_v2(
    root: &SecretKeyBytes,
    request_nonce: &str,
    sealed: &[u8],
) -> Result<Vec<u8>, SealError> {
    if sealed.len() < DEVICE_PEER_SEAL_MAGIC.len() + NONCE_LEN + TAG_LEN {
        return Err(SealError::Malformed);
    }
    if sealed[0..4] != DEVICE_PEER_SEAL_MAGIC {
        return Err(SealError::Malformed);
    }
    let iv = &sealed[4..4 + NONCE_LEN];
    let ct = &sealed[4 + NONCE_LEN..];
    let key = Zeroizing::new(hkdf_sha256_32(
        Some(request_nonce.as_bytes()),
        root.as_bytes(),
        DEVICE_PEER_SEAL_INFO,
    ));
    let mut aad = Vec::with_capacity(DEVICE_PEER_SEAL_MAGIC.len() + request_nonce.len());
    aad.extend_from_slice(&DEVICE_PEER_SEAL_MAGIC);
    aad.extend_from_slice(request_nonce.as_bytes());
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&*key));
    cipher
        .decrypt(
            Nonce::from_slice(iv),
            Payload {
                msg: ct,
                aad: &aad,
            },
        )
        .map_err(|_| SealError::AuthenticationFailed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::{decode_hex, encode_hex};

    // RFC 7748 Section 5.2 & Section 6.1 official test vectors
    #[test]
    fn x25519_matches_rfc7748_official_vectors() {
        // Section 5.2 Vector 1
        let s1: [u8; 32] = decode_hex(
            "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
        )
        .unwrap()
        .try_into()
        .unwrap();
        let u1: [u8; 32] = decode_hex(
            "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
        )
        .unwrap()
        .try_into()
        .unwrap();
        assert_eq!(
            encode_hex(&x25519_scalar_mult(&s1, &u1)),
            "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"
        );

        // Section 5.2 Vector 2
        let s2: [u8; 32] = decode_hex(
            "4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
        )
        .unwrap()
        .try_into()
        .unwrap();
        let u2: [u8; 32] = decode_hex(
            "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
        )
        .unwrap()
        .try_into()
        .unwrap();
        assert_eq!(
            encode_hex(&x25519_scalar_mult(&s2, &u2)),
            "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957"
        );

        // Section 6.1 Diffie-Hellman Alice/Bob vector
        let alice_priv: [u8; 32] = decode_hex(
            "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        )
        .unwrap()
        .try_into()
        .unwrap();
        let bob_priv: [u8; 32] = decode_hex(
            "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb",
        )
        .unwrap()
        .try_into()
        .unwrap();
        let alice_pub = x25519_public_key(&alice_priv);
        let bob_pub = x25519_public_key(&bob_priv);
        assert_eq!(
            encode_hex(&alice_pub),
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
        );
        assert_eq!(
            encode_hex(&bob_pub),
            "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"
        );
        let shared_ab = x25519_diffie_hellman(&alice_priv, &bob_pub).unwrap();
        let shared_ba = x25519_diffie_hellman(&bob_priv, &alice_pub).unwrap();
        assert_eq!(
            encode_hex(&*shared_ab),
            "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"
        );
        assert_eq!(*shared_ab, *shared_ba);

        // Section 5.2 iterated test (1,000 iterations from k = u = 9)
        let mut k = X25519_BASEPOINT;
        let mut u = X25519_BASEPOINT;
        for _ in 0..1000 {
            let next = x25519_scalar_mult(&k, &u);
            u = k;
            k = next;
        }
        assert_eq!(
            encode_hex(&k),
            "684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn x25519_cross_checks_against_ring_agreement() {
        let rng = ring::rand::SystemRandom::new();
        let ring_eph = ring::agreement::EphemeralPrivateKey::generate(&ring::agreement::X25519, &rng).unwrap();
        let ring_pub_bytes: [u8; 32] = ring_eph
            .compute_public_key()
            .unwrap()
            .as_ref()
            .try_into()
            .unwrap();

        let root = SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap();
        let ours = X25519StaticKeyPair::from_account_root(&root);
        let our_shared = x25519_diffie_hellman(ours.secret_key(), &ring_pub_bytes).unwrap();

        let peer_pub = ring::agreement::UnparsedPublicKey::new(
            &ring::agreement::X25519,
            ours.public_key(),
        );
        let ring_shared = ring::agreement::agree_ephemeral(ring_eph, &peer_pub, |bytes| {
            let mut out = [0u8; 32];
            out.copy_from_slice(bytes);
            out
        })
        .unwrap();
        assert_eq!(*our_shared, ring_shared);
    }

    #[test]
    fn x25519_rejects_low_order_points() {
        let secret = [0x42u8; 32];
        assert_eq!(
            x25519_diffie_hellman(&secret, &[0u8; 32]),
            Err(SealError::LowOrderPoint)
        );
    }

    #[test]
    fn x25519_seal_open_binds_context_and_rejects_tamper() {
        let alice = X25519StaticKeyPair::from_account_root(&SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap());
        let bob = X25519StaticKeyPair::from_account_root(&SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap());
        let msg = br#"{"handover":true,"parts":1}"#;

        let sealed = seal_x25519(&alice.public_key(), b"handover:v2", msg).unwrap();
        assert_eq!(&sealed[0..4], &X25519_SEAL_MAGIC);
        assert_eq!(open_x25519(&alice, b"handover:v2", &sealed).unwrap(), msg);

        // Wrong context fails closed
        assert_eq!(
            open_x25519(&alice, b"other-context", &sealed),
            Err(SealError::AuthenticationFailed)
        );
        // Wrong recipient fails closed
        assert_eq!(
            open_x25519(&bob, b"handover:v2", &sealed),
            Err(SealError::AuthenticationFailed)
        );
        // Bit flip in ciphertext fails closed
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert_eq!(
            open_x25519(&alice, b"handover:v2", &tampered),
            Err(SealError::AuthenticationFailed)
        );
    }

    #[test]
    fn device_peer_v2_hmac_and_seal_roundtrip_and_fail_closed() {
        let root_a = SecretKeyBytes::from_hex(&"aa".repeat(32)).unwrap();
        let root_b = SecretKeyBytes::from_hex(&"bb".repeat(32)).unwrap();
        let mac = device_peer_auth_hmac(&root_a, b"GET /identities 1700000000 deadbeef");
        assert!(verify_device_peer_auth_hmac(&root_a, b"GET /identities 1700000000 deadbeef", &mac));
        assert!(!verify_device_peer_auth_hmac(&root_b, b"GET /identities 1700000000 deadbeef", &mac));
        assert!(!verify_device_peer_auth_hmac(&root_a, b"GET /other 1700000000 deadbeef", &mac));

        let sealed = seal_device_peer_v2(&root_a, "0123456789abcdef0123456789abcdef", b"hello-peer").unwrap();
        assert_eq!(&sealed[0..4], &DEVICE_PEER_SEAL_MAGIC);
        assert_eq!(
            open_device_peer_v2(&root_a, "0123456789abcdef0123456789abcdef", &sealed).unwrap(),
            b"hello-peer"
        );
        assert_eq!(
            open_device_peer_v2(&root_a, "ffffffffffffffffffffffffffffffff", &sealed),
            Err(SealError::AuthenticationFailed)
        );
        assert_eq!(
            open_device_peer_v2(&root_b, "0123456789abcdef0123456789abcdef", &sealed),
            Err(SealError::AuthenticationFailed)
        );
    }
}
