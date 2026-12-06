#include "reflet/ecdh.hpp"

#include <cstring>
#include <random>

#include <secp256k1.h>
#include <secp256k1_ecdh.h>

#include "reflet/crypto.hpp"

namespace reflet {

namespace {

int raw_x_hash(unsigned char* output, const unsigned char* x32, const unsigned char* y32,
               void* data) {
  (void)y32;
  (void)data;
  std::memcpy(output, x32, 32);
  return 1;
}

}  // namespace

Ecdh::Ecdh() {
  ctx_ = secp256k1_context_create(SECP256K1_CONTEXT_NONE);
  if (ctx_ == nullptr) return;

  secret_key_.resize(32);
  std::random_device device;
  for (std::size_t i = 0; i < secret_key_.size(); i += 4) {
    std::uint32_t value = device();
    for (std::size_t j = 0; j < 4 && i + j < secret_key_.size(); ++j) {
      secret_key_[i + j] = static_cast<std::uint8_t>(value >> (8 * j));
    }
  }
  if (!secp256k1_ec_seckey_verify(static_cast<secp256k1_context*>(ctx_),
                                  secret_key_.data())) {
    return;
  }

  secp256k1_pubkey pubkey;
  if (!secp256k1_ec_pubkey_create(static_cast<secp256k1_context*>(ctx_), &pubkey,
                                  secret_key_.data())) {
    return;
  }

  public_key_.resize(kEcdhPublicKeySize);
  std::size_t length = public_key_.size();
  if (!secp256k1_ec_pubkey_serialize(static_cast<secp256k1_context*>(ctx_),
                                     public_key_.data(), &length, &pubkey,
                                     SECP256K1_EC_UNCOMPRESSED)) {
    return;
  }
  public_key_.resize(length);
  ok_ = true;
}

Ecdh::~Ecdh() {
  if (ctx_ != nullptr) secp256k1_context_destroy(static_cast<secp256k1_context*>(ctx_));
}

Bytes Ecdh::sign(std::span<const std::uint8_t> handshake_key) const {
  return hmac_sha256(handshake_key, public_key_);
}

Result<Bytes> Ecdh::derive_secret(std::span<const std::uint8_t> remote_public_key,
                                  std::span<const std::uint8_t> handshake_key,
                                  std::span<const std::uint8_t> remote_signature) const {
  if (!ok_) return Error{ErrorCode::unavailable, "local ECDH key is not usable"};
  if (handshake_key.size() != kHandshakeKeySize) {
    return Error{ErrorCode::invalid_argument, "handshake key must be 32 bytes"};
  }

  Bytes expected = hmac_sha256(handshake_key, remote_public_key);
  if (expected.size() != remote_signature.size() ||
      std::memcmp(expected.data(), remote_signature.data(), expected.size()) != 0) {
    return Error{ErrorCode::protocol, "remote ECDH signature does not match"};
  }

  secp256k1_pubkey pubkey;
  if (!secp256k1_ec_pubkey_parse(static_cast<secp256k1_context*>(ctx_), &pubkey,
                                 remote_public_key.data(), remote_public_key.size())) {
    return Error{ErrorCode::protocol, "remote ECDH public key is invalid"};
  }

  Bytes secret(kEcdhSecretSize);
  if (!secp256k1_ecdh(static_cast<secp256k1_context*>(ctx_), secret.data(), &pubkey,
                      secret_key_.data(), raw_x_hash, nullptr)) {
    return Error{ErrorCode::protocol, "ECDH derivation failed"};
  }
  return secret;
}

}  // namespace reflet
