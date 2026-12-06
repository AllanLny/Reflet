#include "reflet/gkcrypt.hpp"

#include <algorithm>

namespace reflet {

namespace {
constexpr std::size_t kHandshakeKeySize = 16;
constexpr std::size_t kEcdhSecretSize = 32;

Bytes gmac_key_material(const Block& key_base, const Block& iv, std::uint64_t index) {
  Bytes data;
  data.reserve(32);
  data.insert(data.end(), key_base.begin(), key_base.end());
  Block counter{};
  counter_add(counter, iv, index * kGmacKeyRefreshIvOffset);
  data.insert(data.end(), counter.begin(), counter.end());
  return data;
}
}  // namespace

GkCrypt::GkCrypt(std::uint8_t index, std::span<const std::uint8_t> handshake_key,
                 std::span<const std::uint8_t> ecdh_secret) {
  if (handshake_key.size() < kHandshakeKeySize || ecdh_secret.size() < kEcdhSecretSize) {
    return;
  }

  Bytes data;
  data.reserve(3 + kHandshakeKeySize + 2);
  data.push_back(1);
  data.push_back(index);
  data.push_back(0);
  data.insert(data.end(), handshake_key.begin(), handshake_key.begin() + kHandshakeKeySize);
  data.push_back(1);
  data.push_back(0);

  Bytes mac = hmac_sha256(ecdh_secret.first(kEcdhSecretSize), data);
  if (mac.size() < 32) return;
  std::copy_n(mac.begin(), 16, key_base_.begin());
  std::copy_n(mac.begin() + 16, 16, iv_.begin());
}

Bytes GkCrypt::keystream(std::uint64_t key_pos, std::size_t size) const {
  Bytes out(size, 0);
  const std::uint64_t first_block = key_pos / kGkBlockSize;
  for (std::size_t offset = 0; offset < size; offset += kGkBlockSize) {
    Block counter{};
    counter_add(counter, iv_, first_block + offset / kGkBlockSize);
    Block encrypted = aes_ecb_block(key_base_, counter);
    std::size_t chunk = std::min(kGkBlockSize, size - offset);
    std::copy_n(encrypted.begin(), chunk, out.begin() + offset);
  }
  return out;
}

void GkCrypt::crypt(std::uint64_t key_pos, std::uint8_t* data, std::size_t size) const {
  Bytes stream = keystream(key_pos, size);
  for (std::size_t i = 0; i < size; ++i) data[i] ^= stream[i];
}

Block GkCrypt::gmac_key_for(std::uint64_t key_pos) const {
  const std::uint64_t index = (key_pos > 0 ? key_pos - 1 : 0) / kGmacKeyRefreshKeyPos;
  Bytes material = gmac_key_material(key_base_, iv_, index);
  Bytes digest = sha256(material);
  Block key{};
  if (digest.size() < 32) return key;
  for (std::size_t i = 0; i < 16; ++i) key[i] = digest[i] ^ digest[i + 16];
  return key;
}

Bytes GkCrypt::gmac(std::uint64_t key_pos, std::span<const std::uint8_t> packet) const {
  Block counter{};
  counter_add(counter, iv_, key_pos / kGkBlockSize);
  return aes_gcm_tag4(gmac_key_for(key_pos), counter, packet);
}

}  // namespace reflet
