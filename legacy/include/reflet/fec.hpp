#pragma once

#include <cstddef>
#include <span>

#include "reflet/bytes.hpp"
#include "reflet/result.hpp"

namespace reflet {

// Cauchy Reed-Solomon over GF(2^8), matching the reference implementation
// (Jerasure, BSD). `buffer` holds k source units followed by m coding units,
// each at `stride` bytes.
Result<bool> fec_decode(Bytes& buffer, std::size_t unit_size, std::size_t stride, unsigned k,
                        unsigned m, std::span<const unsigned> erasures);
Result<bool> fec_encode(Bytes& buffer, std::size_t unit_size, std::size_t stride, unsigned k,
                        unsigned m);

}  // namespace reflet
