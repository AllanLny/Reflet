#include "reflet/rpcrypt.hpp"

#include <cstring>

namespace reflet {

namespace {

struct ChiakiRPCryptCompat {
  std::int32_t target;
  std::uint8_t bright[16];
  std::uint8_t ambassador[16];
};

static_assert(sizeof(ChiakiRPCryptCompat) == 36, "unexpected RpCrypt layout");

}  // namespace

extern "C" {
void chiaki_rpcrypt_init_auth(ChiakiRPCryptCompat* rpcrypt, int target, const std::uint8_t* nonce,
                              const std::uint8_t* morning);
int chiaki_rpcrypt_init_regist(ChiakiRPCryptCompat* rpcrypt, int target,
                               const std::uint8_t* ambassador, std::size_t key_0_off,
                               std::uint32_t pin);
int chiaki_rpcrypt_aeropause(int target, std::size_t key_1_off, std::uint8_t* aeropause,
                             const std::uint8_t* ambassador);
int chiaki_rpcrypt_aeropause_psn(int target, std::size_t key_1_off, std::uint8_t* aeropause,
                                 const std::uint8_t* ambassador);
int chiaki_rpcrypt_init_regist_psn(ChiakiRPCryptCompat* rpcrypt, int target,
                                   const std::uint8_t* ambassador, std::size_t key_0_off,
                                   std::uint8_t* custom_data1, std::uint8_t* data1,
                                   std::uint8_t* data2);
int chiaki_rpcrypt_encrypt(ChiakiRPCryptCompat* rpcrypt, std::uint64_t counter,
                           const std::uint8_t* in, std::uint8_t* out, std::size_t size);
int chiaki_rpcrypt_decrypt(ChiakiRPCryptCompat* rpcrypt, std::uint64_t counter,
                           const std::uint8_t* in, std::uint8_t* out, std::size_t size);
}

RpCrypt RpCrypt::auth(std::int32_t target, std::span<const std::uint8_t> nonce,
                      std::span<const std::uint8_t> morning) {
  RpCrypt crypt;
  if (nonce.size() != 16 || morning.size() != 16) return crypt;
  crypt.state_.target = target;
  chiaki_rpcrypt_init_auth(reinterpret_cast<ChiakiRPCryptCompat*>(&crypt.state_), target,
                           nonce.data(), morning.data());
  return crypt;
}

RpCrypt RpCrypt::registration(std::int32_t target, std::span<const std::uint8_t> ambassador,
                              std::size_t key_0_off, std::uint32_t pin, bool& ok) {
  RpCrypt crypt;
  ok = false;
  if (ambassador.size() != 16) return crypt;
  crypt.state_.target = target;
  int status = chiaki_rpcrypt_init_regist(reinterpret_cast<ChiakiRPCryptCompat*>(&crypt.state_),
                                          target, ambassador.data(), key_0_off, pin);
  ok = status == 0;
  return crypt;
}

Bytes RpCrypt::encrypt(std::uint64_t counter, std::span<const std::uint8_t> in) const {
  Bytes out(in.size());
  if (in.empty()) return out;
  chiaki_rpcrypt_encrypt(const_cast<ChiakiRPCryptCompat*>(
                             reinterpret_cast<const ChiakiRPCryptCompat*>(&state_)),
                         counter, in.data(), out.data(), in.size());
  return out;
}

Bytes RpCrypt::decrypt(std::uint64_t counter, std::span<const std::uint8_t> in) const {
  Bytes out(in.size());
  if (in.empty()) return out;
  chiaki_rpcrypt_decrypt(const_cast<ChiakiRPCryptCompat*>(
                             reinterpret_cast<const ChiakiRPCryptCompat*>(&state_)),
                         counter, in.data(), out.data(), in.size());
  return out;
}

RpCrypt RpCrypt::registration_psn(std::int32_t target,
                                  std::span<const std::uint8_t> ambassador,
                                  std::size_t key_0_off,
                                  std::span<const std::uint8_t> custom_data1,
                                  std::span<const std::uint8_t> data1,
                                  std::span<const std::uint8_t> data2, bool& ok) {
  RpCrypt crypt;
  ok = false;
  if (ambassador.size() != 16 || custom_data1.size() != 16 || data1.size() != 16 ||
      data2.size() != 16) {
    return crypt;
  }
  std::uint8_t custom_copy[16];
  std::uint8_t data1_copy[16];
  std::uint8_t data2_copy[16];
  std::memcpy(custom_copy, custom_data1.data(), 16);
  std::memcpy(data1_copy, data1.data(), 16);
  std::memcpy(data2_copy, data2.data(), 16);
  crypt.state_.target = target;
  int status = chiaki_rpcrypt_init_regist_psn(
      reinterpret_cast<ChiakiRPCryptCompat*>(&crypt.state_), target, ambassador.data(),
      key_0_off, custom_copy, data1_copy, data2_copy);
  ok = status == 0;
  return crypt;
}

Bytes RpCrypt::aeropause_psn(std::size_t key_1_off) const {
  Bytes out(16);
  chiaki_rpcrypt_aeropause_psn(state_.target, key_1_off, out.data(), state_.ambassador);
  return out;
}

Bytes RpCrypt::aeropause(std::size_t key_1_off) const {
  Bytes out(16);
  chiaki_rpcrypt_aeropause(state_.target, key_1_off, out.data(), state_.ambassador);
  return out;
}

Bytes RpCrypt::bright() const {
  return Bytes(std::begin(state_.bright), std::end(state_.bright));
}

Bytes RpCrypt::ambassador() const {
  return Bytes(std::begin(state_.ambassador), std::end(state_.ambassador));
}

}  // namespace reflet
