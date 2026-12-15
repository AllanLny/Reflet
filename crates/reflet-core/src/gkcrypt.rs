//! Session stream cipher (GKCrypt).
//!
//! Derives the session key and IV from the handshake key and ECDH secret,
//! produces the XOR keystream, and computes the per-packet GMAC. Mirrors the
//! C++ reference, including the 45000/44910 key-refresh schedule.

use crate::crypto::{
    aes_gcm_tag4, counter_add, hmac_sha256, sha256, AesEcb, Block, GK_BLOCK_SIZE,
    GMAC_KEY_REFRESH_IV_OFFSET, GMAC_KEY_REFRESH_KEY_POS, GMAC_SIZE,
};

/// Tracks the high 32 bits of the console key position across packet wraps.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyState {
    prev: u64,
}

impl KeyState {
    /// Reconstructs the full key position for a packet. The comparison is the
    /// same RFC1982-style 32-bit sequence arithmetic used by chiaki-ng.
    pub fn request_pos(&self, low: u32) -> u64 {
        let prev_low = self.prev as u32;
        let mut high = (self.prev >> 32) as u32;
        if seq32_gt(low, prev_low) && low < prev_low {
            high = high.wrapping_add(1);
        } else if seq32_lt(low, prev_low) && low > prev_low && high != 0 {
            high = high.wrapping_sub(1);
        }
        (u64::from(high) << 32) | u64::from(low)
    }

    /// Commits a validated key position.
    pub fn commit(&mut self, pos: u64) {
        self.prev = pos;
    }
}

fn seq32_gt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

fn seq32_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// Stream cipher for one session direction.
pub struct GkCrypt {
    key_base: Block,
    iv: Block,
    aes: AesEcb,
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
        let aes = AesEcb::new(&key_base);
        Some(Self { key_base, iv, aes })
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
    ///
    /// The stream is indexed by absolute byte position: a `key_pos` that is
    /// not block-aligned starts inside that block's stream and continues
    /// across block boundaries, like chiaki's `padding_pre` handling in
    /// `chiaki_gkcrypt_decrypt`.
    pub fn keystream(&self, key_pos: u64, size: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(size);
        let mut block = key_pos / GK_BLOCK_SIZE as u64;
        let mut offset = (key_pos % GK_BLOCK_SIZE as u64) as usize;
        while out.len() < size {
            let mut counter = [0_u8; 16];
            counter_add(&mut counter, &self.iv, block);
            let encrypted = self.aes.encrypt_block(&counter);
            let take = (GK_BLOCK_SIZE - offset).min(size - out.len());
            out.extend_from_slice(&encrypted[offset..offset + take]);
            block += 1;
            offset = 0;
        }
        out
    }

    /// XORs `data` with the keystream in place, without allocating.
    ///
    /// `key_pos` is an arbitrary byte position in the stream, not a block
    /// boundary; the feedback packets advance it by 56 bytes, so most packets
    /// start mid-block.
    pub fn crypt(&self, key_pos: u64, data: &mut [u8]) {
        let mut block = key_pos / GK_BLOCK_SIZE as u64;
        let mut offset = (key_pos % GK_BLOCK_SIZE as u64) as usize;
        let mut position = 0_usize;
        while position < data.len() {
            let mut counter = [0_u8; 16];
            counter_add(&mut counter, &self.iv, block);
            let encrypted = self.aes.encrypt_block(&counter);
            let take = (GK_BLOCK_SIZE - offset).min(data.len() - position);
            for (byte, mask) in data[position..position + take]
                .iter_mut()
                .zip(&encrypted[offset..offset + take])
            {
                *byte ^= mask;
            }
            position += take;
            block += 1;
            offset = 0;
        }
    }

    fn gmac_key_for(&self, key_pos: u64) -> Block {
        let index = if key_pos > 0 { key_pos - 1 } else { 0 } / GMAC_KEY_REFRESH_KEY_POS;
        // chiaki gkcrypt: the index-0 key is derived from key_base; every
        // later refresh derives from that index-0 key (key_gmac_base), not
        // from key_base again. Using key_base here breaks every GMAC once
        // key_pos crosses the first refresh boundary.
        let mut prefix = {
            let mut material = Vec::with_capacity(32);
            material.extend_from_slice(&self.key_base);
            let mut counter = [0_u8; 16];
            counter_add(&mut counter, &self.iv, 0);
            material.extend_from_slice(&counter);
            let digest = sha256(&material);
            let mut key = [0_u8; 16];
            for index in 0..16 {
                key[index] = digest[index] ^ digest[index + 16];
            }
            key
        };
        if index > 0 {
            let mut material = Vec::with_capacity(32);
            material.extend_from_slice(&prefix);
            let mut counter = [0_u8; 16];
            counter_add(&mut counter, &self.iv, index * GMAC_KEY_REFRESH_IV_OFFSET);
            material.extend_from_slice(&counter);
            let digest = sha256(&material);
            for index in 0..16 {
                prefix[index] = digest[index] ^ digest[index + 16];
            }
        }
        prefix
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
    fn crypt_handles_a_mid_block_key_pos() {
        let crypt = GkCrypt::new(2, &[0x11_u8; 16], &[0x22_u8; 32]).expect("valid");
        let plain = b"feedback state payload 28 bytes";
        let key_pos = 72_u64; // 72 % 16 == 8, like the feedback states after the first
        let aligned = key_pos - key_pos % 16;
        let stream = crypt.keystream(aligned, (key_pos - aligned) as usize + plain.len());

        let mut data = plain.to_vec();
        crypt.crypt(key_pos, &mut data);
        let expected: Vec<u8> = plain
            .iter()
            .zip(&stream[(key_pos - aligned) as usize..])
            .map(|(byte, mask)| byte ^ mask)
            .collect();
        assert_eq!(data, expected);

        crypt.crypt(key_pos, &mut data);
        assert_eq!(&data[..], &plain[..]);
    }

    #[test]
    fn short_key_material_is_rejected() {
        assert!(GkCrypt::new(0, &[0_u8; 8], &[0_u8; 32]).is_none());
        assert!(GkCrypt::new(0, &[0_u8; 16], &[0_u8; 16]).is_none());
    }

    #[test]
    fn key_state_wraps_the_high_word() {
        let mut state = KeyState::default();
        state.commit(0xffff_fff0);
        assert_eq!(state.request_pos(0x10), 0x1_0000_0010);
        state.commit(state.request_pos(0x10));
        assert_eq!(state.request_pos(0x20), 0x1_0000_0020);
    }
}
