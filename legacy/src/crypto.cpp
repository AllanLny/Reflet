#include "reflet/crypto.hpp"

#include <algorithm>
#include <cstring>

#if defined(__APPLE__)
#include <CommonCrypto/CommonCryptor.h>
#include <CommonCrypto/CommonDigest.h>
#include <CommonCrypto/CommonHMAC.h>
#endif

namespace reflet {

bool crypto_available() {
#if defined(__APPLE__)
  return true;
#else
  return false;
#endif
}

Bytes sha256(std::span<const std::uint8_t> data) {
  Bytes out(32);
#if defined(__APPLE__)
  CC_SHA256(data.data(), static_cast<CC_LONG>(data.size()), out.data());
#endif
  return out;
}

Bytes hmac_sha256(std::span<const std::uint8_t> key, std::span<const std::uint8_t> data) {
  Bytes out(32);
#if defined(__APPLE__)
  CCHmac(kCCHmacAlgSHA256, key.data(), key.size(), data.data(), data.size(), out.data());
#endif
  return out;
}

Block aes_ecb_block(const Block& key, const Block& in) {
  Block out{};
#if defined(__APPLE__)
  std::size_t written = 0;
  CCCrypt(kCCEncrypt, kCCAlgorithmAES, kCCOptionECBMode, key.data(), kCCKeySizeAES128,
          nullptr, in.data(), in.size(), out.data(), out.size(), &written);
#endif
  return out;
}

void counter_add(Block& out, const Block& base, std::uint64_t value) {
  std::size_t i = 0;
  std::uint64_t carry = value;
  for (; i < base.size() && carry; ++i) {
    std::uint64_t sum = static_cast<std::uint64_t>(base[i]) + carry;
    out[i] = static_cast<std::uint8_t>(sum & 0xff);
    carry = sum >> 8;
  }
  for (; i < base.size(); ++i) out[i] = base[i];
}

namespace {

void gf_mul(std::uint8_t* x, const std::uint8_t* h) {
  std::uint8_t z[16] = {0};
  std::uint8_t v[16];
  std::memcpy(v, h, 16);
  for (int i = 0; i < 128; ++i) {
    if ((x[i / 8] >> (7 - (i % 8))) & 1) {
      for (int j = 0; j < 16; ++j) z[j] ^= v[j];
    }
    bool lsb = (v[15] & 1) != 0;
    for (int j = 15; j > 0; --j) v[j] = static_cast<std::uint8_t>((v[j] >> 1) | (v[j - 1] << 7));
    v[0] = static_cast<std::uint8_t>(v[0] >> 1);
    if (lsb) v[0] ^= 0xe1;
  }
  std::memcpy(x, z, 16);
}

void ghash_block(std::uint8_t* y, const std::uint8_t* h, const std::uint8_t* block) {
  for (int i = 0; i < 16; ++i) y[i] ^= block[i];
  gf_mul(y, h);
}

void ghash_bytes(std::uint8_t* y, const std::uint8_t* h,
                 std::span<const std::uint8_t> data) {
  std::size_t full = data.size() / 16 * 16;
  for (std::size_t off = 0; off < full; off += 16) ghash_block(y, h, data.data() + off);
  if (full < data.size()) {
    std::uint8_t block[16] = {0};
    std::memcpy(block, data.data() + full, data.size() - full);
    ghash_block(y, h, block);
  }
}

void put_be64(std::uint8_t* out, std::uint64_t value) {
  for (int i = 0; i < 8; ++i) out[7 - i] = static_cast<std::uint8_t>(value >> (8 * i));
}

}  // namespace

Bytes aes_gcm_tag4(const Block& key, std::span<const std::uint8_t> iv,
                   std::span<const std::uint8_t> aad) {
  Block h = aes_ecb_block(key, Block{});
  Block j0{};
  if (iv.size() == 12) {
    std::copy(iv.begin(), iv.end(), j0.begin());
    j0[15] = 1;
  } else {
    std::uint8_t y[16] = {0};
    ghash_bytes(y, h.data(), iv);
    std::uint8_t tail[16] = {0};
    put_be64(tail + 8, static_cast<std::uint64_t>(iv.size()) * 8);
    ghash_block(y, h.data(), tail);
    std::memcpy(j0.data(), y, 16);
  }

  std::uint8_t s[16] = {0};
  ghash_bytes(s, h.data(), aad);
  std::uint8_t tail[16] = {0};
  put_be64(tail, static_cast<std::uint64_t>(aad.size()) * 8);
  ghash_block(s, h.data(), tail);

  Block mask = aes_ecb_block(key, j0);
  for (int i = 0; i < 16; ++i) s[i] ^= mask[i];
  return Bytes(s, s + kGmacSize);
}

Bytes aes_cfb128(const Block& key, const Block& iv, std::span<const std::uint8_t> in,
                 bool encrypt) {
  Bytes out(in.size());
#if defined(__APPLE__)
  CCCryptorRef cryptor = nullptr;
  CCOperation op = encrypt ? kCCEncrypt : kCCDecrypt;
  if (CCCryptorCreateWithMode(op, kCCModeCFB, kCCAlgorithmAES, ccNoPadding, iv.data(),
                              key.data(), key.size(), nullptr, 0, 0, 0, &cryptor) !=
      kCCSuccess) {
    return out;
  }
  std::size_t moved = 0;
  CCCryptorUpdate(cryptor, in.data(), in.size(), out.data(), out.size(), &moved);
  CCCryptorRelease(cryptor);
#endif
  return out;
}

namespace {

constexpr char kBase64Alphabet[] =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

int base64_value(char c) {
  if (c >= 'A' && c <= 'Z') return c - 'A';
  if (c >= 'a' && c <= 'z') return c - 'a' + 26;
  if (c >= '0' && c <= '9') return c - '0' + 52;
  if (c == '+') return 62;
  if (c == '/') return 63;
  return -1;
}

}  // namespace

Bytes base64_decode(std::string_view in) {
  Bytes out;
  std::uint32_t buffer = 0;
  int bits = 0;
  for (char c : in) {
    if (c == '=' || c == '\r' || c == '\n' || c == ' ' || c == '\t') continue;
    int value = base64_value(c);
    if (value < 0) return {};
    buffer = (buffer << 6) | static_cast<std::uint32_t>(value);
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out.push_back(static_cast<std::uint8_t>((buffer >> bits) & 0xff));
    }
  }
  return out;
}

std::string base64_encode(std::span<const std::uint8_t> in) {
  std::string out;
  out.reserve(((in.size() + 2) / 3) * 4);
  std::size_t i = 0;
  while (i + 3 <= in.size()) {
    std::uint32_t v = (in[i] << 16) | (in[i + 1] << 8) | in[i + 2];
    out.push_back(kBase64Alphabet[(v >> 18) & 63]);
    out.push_back(kBase64Alphabet[(v >> 12) & 63]);
    out.push_back(kBase64Alphabet[(v >> 6) & 63]);
    out.push_back(kBase64Alphabet[v & 63]);
    i += 3;
  }
  if (i + 1 == in.size()) {
    std::uint32_t v = in[i] << 16;
    out.push_back(kBase64Alphabet[(v >> 18) & 63]);
    out.push_back(kBase64Alphabet[(v >> 12) & 63]);
    out += "==";
  } else if (i + 2 == in.size()) {
    std::uint32_t v = (in[i] << 16) | (in[i + 1] << 8);
    out.push_back(kBase64Alphabet[(v >> 18) & 63]);
    out.push_back(kBase64Alphabet[(v >> 12) & 63]);
    out.push_back(kBase64Alphabet[(v >> 6) & 63]);
    out.push_back('=');
  }
  return out;
}

std::string hex_encode(std::span<const std::uint8_t> in) {
  static constexpr char kHex[] = "0123456789abcdef";
  std::string out;
  out.reserve(in.size() * 2);
  for (std::uint8_t byte : in) {
    out.push_back(kHex[byte >> 4]);
    out.push_back(kHex[byte & 0x0f]);
  }
  return out;
}

Bytes hex_decode(std::string_view in) {
  Bytes out;
  int high = -1;
  for (char c : in) {
    int value;
    if (c >= '0' && c <= '9') {
      value = c - '0';
    } else if (c >= 'a' && c <= 'f') {
      value = c - 'a' + 10;
    } else if (c >= 'A' && c <= 'F') {
      value = c - 'A' + 10;
    } else {
      continue;
    }
    if (high < 0) {
      high = value;
    } else {
      out.push_back(static_cast<std::uint8_t>((high << 4) | value));
      high = -1;
    }
  }
  return out;
}

}  // namespace reflet
