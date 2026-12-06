#pragma once

#include <array>
#include <cstdint>
#include <span>
#include <string>
#include <string_view>

#include "reflet/bytes.hpp"

namespace reflet {

using Block = std::array<std::uint8_t, 16>;

inline constexpr std::size_t kGkBlockSize = 16;
inline constexpr std::size_t kGmacSize = 4;
inline constexpr std::uint64_t kGmacKeyRefreshKeyPos = 45000;
inline constexpr std::uint64_t kGmacKeyRefreshIvOffset = 44910;

bool crypto_available();

Bytes sha256(std::span<const std::uint8_t> data);
Bytes hmac_sha256(std::span<const std::uint8_t> key, std::span<const std::uint8_t> data);

Block aes_ecb_block(const Block& key, const Block& in);

// Chiaki/Asobi counter: 16-byte little-endian integer, byte 0 is least significant.
void counter_add(Block& out, const Block& base, std::uint64_t value);

Bytes aes_gcm_tag4(const Block& key, std::span<const std::uint8_t> iv,
                   std::span<const std::uint8_t> aad);
Bytes aes_cfb128(const Block& key, const Block& iv, std::span<const std::uint8_t> in, bool encrypt);

Bytes base64_decode(std::string_view in);
std::string base64_encode(std::span<const std::uint8_t> in);
std::string hex_encode(std::span<const std::uint8_t> in);
Bytes hex_decode(std::string_view in);

}  // namespace reflet
