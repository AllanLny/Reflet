#pragma once

#include <cstdint>
#include <span>

#include "reflet/bytes.hpp"
#include "reflet/crypto.hpp"

namespace reflet {

// Derives and applies the session stream cipher described in docs/protocol-spec.md.
class GkCrypt {
 public:
  GkCrypt(std::uint8_t index, std::span<const std::uint8_t> handshake_key,
          std::span<const std::uint8_t> ecdh_secret);

  const Block& key_base() const { return key_base_; }
  const Block& iv() const { return iv_; }

  Bytes keystream(std::uint64_t key_pos, std::size_t size) const;
  void crypt(std::uint64_t key_pos, std::uint8_t* data, std::size_t size) const;
  Bytes gmac(std::uint64_t key_pos, std::span<const std::uint8_t> packet) const;

 private:
  Block gmac_key_for(std::uint64_t key_pos) const;

  Block key_base_{};
  Block iv_{};
};

}  // namespace reflet
