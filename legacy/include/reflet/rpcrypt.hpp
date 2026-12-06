#pragma once

#include <cstdint>
#include <span>

#include "reflet/bytes.hpp"

namespace reflet {

// Layout of the vendored registration cipher state (target + two 16-byte keys).
struct RpCryptState {
  std::int32_t target{0};
  std::uint8_t bright[16]{};
  std::uint8_t ambassador[16]{};
};

// Registration/session-auth cipher from the reference implementation.
// Derived from AGPL-3.0 code; see LICENSE and NOTICE.md.
class RpCrypt {
 public:
  static RpCrypt auth(std::int32_t target, std::span<const std::uint8_t> nonce,
                      std::span<const std::uint8_t> morning);

  static RpCrypt registration(std::int32_t target, std::span<const std::uint8_t> ambassador,
                              std::size_t key_0_off, std::uint32_t pin, bool& ok);

  Bytes encrypt(std::uint64_t counter, std::span<const std::uint8_t> in) const;
  Bytes decrypt(std::uint64_t counter, std::span<const std::uint8_t> in) const;
  static RpCrypt registration_psn(std::int32_t target,
                                  std::span<const std::uint8_t> ambassador,
                                  std::size_t key_0_off,
                                  std::span<const std::uint8_t> custom_data1,
                                  std::span<const std::uint8_t> data1,
                                  std::span<const std::uint8_t> data2, bool& ok);

  Bytes aeropause(std::size_t key_1_off) const;
  Bytes aeropause_psn(std::size_t key_1_off) const;

  const RpCryptState& state() const { return state_; }
  Bytes bright() const;
  Bytes ambassador() const;

 private:
  RpCryptState state_{};
};

}  // namespace reflet
