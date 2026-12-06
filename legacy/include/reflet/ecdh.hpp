#pragma once

#include <cstdint>
#include <span>

#include "reflet/bytes.hpp"
#include "reflet/result.hpp"

namespace reflet {

inline constexpr std::size_t kEcdhSecretSize = 32;
inline constexpr std::size_t kEcdhPublicKeySize = 65;  // uncompressed SEC1
inline constexpr std::size_t kHandshakeKeySize = 16;

// secp256k1 key pair. The "signature" exchanged on the wire is not ECDSA:
// it is HMAC-SHA256(handshake_key, public_key), 32 bytes.
class Ecdh {
 public:
  Ecdh();
  ~Ecdh();
  Ecdh(const Ecdh&) = delete;
  Ecdh& operator=(const Ecdh&) = delete;

  bool ok() const { return ok_; }

  const Bytes& public_key() const { return public_key_; }

  Bytes sign(std::span<const std::uint8_t> handshake_key) const;

  // Verifies the remote signature and returns the shared secret (X coordinate).
  Result<Bytes> derive_secret(std::span<const std::uint8_t> remote_public_key,
                              std::span<const std::uint8_t> handshake_key,
                              std::span<const std::uint8_t> remote_signature) const;

 private:
  void* ctx_{nullptr};
  Bytes secret_key_;
  Bytes public_key_;
  bool ok_{false};
};

}  // namespace reflet
