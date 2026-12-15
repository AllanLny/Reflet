//! Cryptographic primitives used by the Remote Play protocol.
//!
//! The console uses AES-128 primitives with two unusual conventions: the
//! stream counter is a little-endian integer, and GMAC is the first four bytes
//! of an AES-GCM tag computed over the packet as AAD. The implementation is a
//! direct port of the C++ reference, including its GHASH length-block
//! ordering, so behaviour matches byte for byte.

use aes::cipher::{BlockEncrypt, KeyInit};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// AES block size.
pub type Block = [u8; 16];

/// GKCrypt block size.
pub const GK_BLOCK_SIZE: usize = 16;
/// GMAC length carried in packets.
pub const GMAC_SIZE: usize = 4;
/// Key position period at which the GMAC key refreshes.
pub const GMAC_KEY_REFRESH_KEY_POS: u64 = 45_000;
/// IV offset used when deriving a refreshed GMAC key.
pub const GMAC_KEY_REFRESH_IV_OFFSET: u64 = 44_910;

/// SHA-256 digest.
pub fn sha256(data: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().to_vec()
}

/// HMAC-SHA256.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Verifies an HMAC-SHA256 tag in constant time.
pub fn hmac_sha256_verify(key: &[u8], data: &[u8], expected: &[u8]) -> bool {
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(data);
    mac.verify_slice(expected).is_ok()
}

/// Encrypts one AES-128 block.
pub fn aes_ecb_block(key: &Block, input: &Block) -> Block {
    AesEcb::new(key).encrypt_block(input)
}

/// A cached AES-128 key schedule for the hot packet path.
pub struct AesEcb {
    cipher: aes::Aes128,
}

impl AesEcb {
    /// Builds the key schedule once.
    pub fn new(key: &Block) -> Self {
        Self {
            cipher: aes::Aes128::new_from_slice(key).expect("AES-128 key is 16 bytes"),
        }
    }

    /// Encrypts one block with the cached schedule.
    pub fn encrypt_block(&self, input: &Block) -> Block {
        let mut block = aes::Block::clone_from_slice(input);
        self.cipher.encrypt_block(&mut block);
        block.into()
    }
}

/// Adds an integer to the little-endian counter used by the console.
pub fn counter_add(out: &mut Block, base: &Block, value: u64) {
    let mut carry = value;
    let mut index = 0;
    while index < base.len() && carry != 0 {
        let sum = u64::from(base[index]) + carry;
        out[index] = (sum & 0xff) as u8;
        carry = sum >> 8;
        index += 1;
    }
    while index < base.len() {
        out[index] = base[index];
        index += 1;
    }
}

fn gf_mul(x: &mut Block, h: &Block) {
    let mut z = [0_u8; 16];
    let mut v = *h;
    for bit in 0..128 {
        if (x[bit / 8] >> (7 - (bit % 8))) & 1 == 1 {
            for (slot, value) in z.iter_mut().zip(v.iter()) {
                *slot ^= value;
            }
        }
        let lsb = v[15] & 1 != 0;
        for index in (1..16).rev() {
            v[index] = (v[index] >> 1) | (v[index - 1] << 7);
        }
        v[0] >>= 1;
        if lsb {
            v[0] ^= 0xe1;
        }
    }
    *x = z;
}

fn ghash_block(y: &mut Block, h: &Block, block: &[u8]) {
    for index in 0..16 {
        y[index] ^= block[index];
    }
    gf_mul(y, h);
}

fn ghash_bytes(y: &mut Block, h: &Block, data: &[u8]) {
    let full = data.len() / 16 * 16;
    for offset in (0..full).step_by(16) {
        ghash_block(y, h, &data[offset..offset + 16]);
    }
    if full < data.len() {
        let mut block = [0_u8; 16];
        block[..data.len() - full].copy_from_slice(&data[full..]);
        ghash_block(y, h, &block);
    }
}

fn put_be64(out: &mut [u8], value: u64) {
    for index in 0..8 {
        out[7 - index] = (value >> (8 * index)) as u8;
    }
}

/// Computes the 4-byte AES-GCM tag used by the Takion channel.
pub fn aes_gcm_tag4(key: &Block, iv: &[u8], aad: &[u8]) -> Vec<u8> {
    let h = aes_ecb_block(key, &[0_u8; 16]);
    let mut j0 = [0_u8; 16];
    if iv.len() == 12 {
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
    } else {
        let mut y = [0_u8; 16];
        ghash_bytes(&mut y, &h, iv);
        let mut tail = [0_u8; 16];
        put_be64(&mut tail[8..], (iv.len() as u64) * 8);
        ghash_block(&mut y, &h, &tail);
        j0 = y;
    }

    let mut s = [0_u8; 16];
    ghash_bytes(&mut s, &h, aad);
    let mut tail = [0_u8; 16];
    put_be64(&mut tail, (aad.len() as u64) * 8);
    ghash_block(&mut s, &h, &tail);

    let mask = aes_ecb_block(key, &j0);
    for index in 0..16 {
        s[index] ^= mask[index];
    }
    s[..GMAC_SIZE].to_vec()
}

/// Encodes bytes as base64.
pub fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut index = 0;
    while index + 3 <= input.len() {
        let value = (u32::from(input[index]) << 16)
            | (u32::from(input[index + 1]) << 8)
            | u32::from(input[index + 2]);
        out.push(ALPHABET[((value >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 12) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 6) & 63) as usize] as char);
        out.push(ALPHABET[(value & 63) as usize] as char);
        index += 3;
    }
    if index + 1 == input.len() {
        let value = u32::from(input[index]) << 16;
        out.push(ALPHABET[((value >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 12) & 63) as usize] as char);
        out.push_str("==");
    } else if index + 2 == input.len() {
        let value = (u32::from(input[index]) << 16) | (u32::from(input[index + 1]) << 8);
        out.push(ALPHABET[((value >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 12) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes base64, returning an empty vector on invalid input.
pub fn base64_decode(input: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buffer = 0_u32;
    let mut bits = 0;
    for byte in input.bytes() {
        if matches!(byte, b'=' | b'\r' | b'\n' | b' ' | b'\t') {
            continue;
        }
        let Some(value) = base64_value(byte) else {
            return Vec::new();
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    out
}

/// Encodes bytes as lowercase hexadecimal.
pub fn hex_encode(input: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(input.len() * 2);
    for byte in input {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Decodes hexadecimal, ignoring non-hex characters.
pub fn hex_decode(input: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut high: Option<u8> = None;
    for byte in input.bytes() {
        let value = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => continue,
        };
        match high.take() {
            None => high = Some(value),
            Some(high) => out.push((high << 4) | value),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gcm_tag4_matches_reference_vectors() {
        let key = [0_u8; 16];
        assert_eq!(
            hex_encode(&aes_gcm_tag4(&key, &[0_u8; 12], &[])),
            "58e2fcce"
        );
        assert_eq!(
            hex_encode(&aes_gcm_tag4(&key, &[0_u8; 16], &[1, 2, 3, 4, 5])),
            "6f2afd96"
        );
    }

    #[test]
    fn counter_is_little_endian() {
        let mut base = [0_u8; 16];
        base[0] = 0xff;
        base[1] = 0x01;
        let mut out = [0_u8; 16];
        counter_add(&mut out, &base, 2);
        assert_eq!(out[0], 0x01);
        assert_eq!(out[1], 0x02);
        assert_eq!(out[15], 0x00);
    }

    #[test]
    fn base64_round_trips() {
        let raw = [0x01, 0x02, 0x03, 0x04, 0xff];
        let encoded = base64_encode(&raw);
        assert_eq!(base64_decode(&encoded), raw);
        assert!(base64_decode("").is_empty());
    }

    #[test]
    fn hex_round_trips() {
        let raw = [0xde, 0xad, 0xbe, 0xef];
        assert_eq!(hex_encode(&raw), "deadbeef");
        assert_eq!(hex_decode("DEADBEEF"), raw);
    }
}
