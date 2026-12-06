//! Session stream cipher (GKCrypt).
//!
//! Derives the session key and IV from the handshake key and ECDH secret,
//! produces the XOR keystream, and computes the per-packet GMAC. Mirrors the
//! C++ reference, including the 45000/44910 key-refresh schedule.

use crate::crypto::{
    aes_ecb_block, aes_gcm_tag4, counter_add, hmac_sha256, sha256, Block, GK_BLOCK_SIZE,
    GMAC_KEY_REFRESH_IV_OFFSET, GMAC_KEY_REFRESH_KEY_POS, GMAC_SIZE,
};

/// Stream cipher for one session direction.
pub struct GkCrypt {
    key_base: Block,
    iv: Block,
}

impl GkCrypt {
    /// Derives a session cipher, or returns `None` when key material is short.
    pub fn new(index: u8, handshake_key: &[u8], ecdh_secret: &[u8]) -> Option<Self> {
        if handshake_key.len() < 16 || ecdh_secret.len() < 32 {
            return None;
        }
        let mut data = Vec::with_capacity(21);
        data.extend_from_slice(&[1, index, 0]);
        data.extend_from_slice(&handshake_key[..16]);
        data.extend_from_slice(&[1, 0]);
        let mac = hmac_sha256(&ecdh_secret[..32], &data);
        let mut key_base = [0_u8; 16];
        let mut iv = [0_u8; 16];
        key_base.copy_from_slice(&mac[..16]);
        iv.copy_from_slice(&mac[16..32]);
        Some(Self { key_base, iv })
    }

    /// Session key base.
    pub fn key_base(&self) -> &Block {
        &self.key_base
    }

    /// Session IV.
    pub fn iv(&self) -> &Block {
        &self.iv
    }

    /// Returns the XOR keystream for a packet at `key_pos`.
    pub fn keystream(&self, key_pos: u64, size: usize) -> Vec<u8> {
        let mut out = vec![0_u8; size];
        let first_block = key_pos / GK_BLOCK_SIZE as u64;
        for offset in (0..size).step_by(GK_BLOCK_SIZE) {
            let mut counter = [0_u8; 16];
            counter_add(
                &mut counter,
                &self.iv,
                first_block + (offset / GK_BLOCK_SIZE) as u64,
            );
            let encrypted = aes_ecb_block(&self.key_base, &counter);
            let chunk = GK_BLOCK_SIZE.min(size - offset);
            out[offset..offset + chunk].copy_from_slice(&encrypted[..chunk]);
        }
        out
    }

    /// XORs `data` with the keystream in place.
    pub fn crypt(&self, key_pos: u64, data: &mut [u8]) {
        let stream = self.keystream(key_pos, data.len());
        for (byte, mask) in data.iter_mut().zip(stream.iter()) {
            *byte ^= mask;
        }
    }

    fn gmac_key_for(&self, key_pos: u64) -> Block {
        let index = if key_pos > 0 { key_pos - 1 } else { 0 } / GMAC_KEY_REFRESH_KEY_POS;
        let mut material = Vec::with_capacity(32);
        material.extend_from_slice(&self.key_base);
        let mut counter = [0_u8; 16];
        counter_add(&mut counter, &self.iv, index * GMAC_KEY_REFRESH_IV_OFFSET);
        material.extend_from_slice(&counter);
        let digest = sha256(&material);
        let mut key = [0_u8; 16];
        for index in 0..16 {
            key[index] = digest[index] ^ digest[index + 16];
        }
        key
    }

    /// Computes the 4-byte GMAC for a packet at `key_pos`.
    pub fn gmac(&self, key_pos: u64, packet: &[u8]) -> Vec<u8> {
        let mut counter = [0_u8; 16];
        counter_add(&mut counter, &self.iv, key_pos / GK_BLOCK_SIZE as u64);
        aes_gcm_tag4(&self.gmac_key_for(key_pos), &counter, packet)
            .into_iter()
            .take(GMAC_SIZE)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypt_round_trips_and_derives_iv() {
        let handshake_key = [0x11_u8; 16];
        let secret = [0x22_u8; 32];
        let crypt = GkCrypt::new(0, &handshake_key, &secret).expect("valid key material");
        assert_ne!(crypt.iv(), &[0_u8; 16]);

        let plain = b"takion test payload";
        let mut data = plain.to_vec();
        crypt.crypt(32, &mut data);
        assert_ne!(data, plain);
        crypt.crypt(32, &mut data);
        assert_eq!(data, plain);
    }

    #[test]
    fn keystream_and_gmac_are_stable() {
        let crypt = GkCrypt::new(0, &[0x11_u8; 16], &[0x22_u8; 32]).expect("valid");
        assert_eq!(crypt.keystream(0, 16).len(), 16);
        let plain = b"takion test payload";
        assert_eq!(crypt.gmac(16, plain), crypt.gmac(16, plain));
        assert_eq!(crypt.gmac(16, plain).len(), GMAC_SIZE);
    }

    #[test]
    fn short_key_material_is_rejected() {
        assert!(GkCrypt::new(0, &[0_u8; 8], &[0_u8; 32]).is_none());
        assert!(GkCrypt::new(0, &[0_u8; 16], &[0_u8; 16]).is_none());
    }
}
