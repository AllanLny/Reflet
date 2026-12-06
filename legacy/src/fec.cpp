#include "reflet/fec.hpp"

#include <cstring>
#include <vector>

namespace reflet {

namespace {

// GF(2^8) with the primitive polynomial 0x11d, as used by the reference.
struct GfTables {
  std::uint8_t exp[512]{};
  std::uint8_t log[256]{};

  GfTables() {
    int value = 1;
    for (int i = 0; i < 255; ++i) {
      exp[i] = static_cast<std::uint8_t>(value);
      log[value] = static_cast<std::uint8_t>(i);
      value <<= 1;
      if (value & 0x100) value ^= 0x11d;
    }
    for (int i = 255; i < 512; ++i) exp[i] = exp[i - 255];
  }
};

const GfTables& tables() {
  static GfTables instance;
  return instance;
}

std::uint8_t gf_mul(std::uint8_t a, std::uint8_t b) {
  if (a == 0 || b == 0) return 0;
  const GfTables& t = tables();
  return t.exp[t.log[a] + t.log[b]];
}

std::uint8_t gf_inv(std::uint8_t a) {
  const GfTables& t = tables();
  return t.exp[255 - t.log[a]];
}

std::uint8_t gf_div(std::uint8_t a, std::uint8_t b) {
  if (a == 0) return 0;
  return gf_mul(a, gf_inv(b));
}

// Inverts an n x n matrix in place over GF(2^8); returns false if singular.
bool invert(std::vector<std::uint8_t>& matrix, unsigned n) {
  std::vector<std::uint8_t> inverse(n * n, 0);
  for (unsigned i = 0; i < n; ++i) inverse[i * n + i] = 1;

  for (unsigned col = 0; col < n; ++col) {
    unsigned pivot = col;
    while (pivot < n && matrix[pivot * n + col] == 0) ++pivot;
    if (pivot == n) return false;
    if (pivot != col) {
      for (unsigned j = 0; j < n; ++j) {
        std::swap(matrix[col * n + j], matrix[pivot * n + j]);
        std::swap(inverse[col * n + j], inverse[pivot * n + j]);
      }
    }

    std::uint8_t factor = gf_inv(matrix[col * n + col]);
    for (unsigned j = 0; j < n; ++j) {
      matrix[col * n + j] = gf_mul(matrix[col * n + j], factor);
      inverse[col * n + j] = gf_mul(inverse[col * n + j], factor);
    }

    for (unsigned row = 0; row < n; ++row) {
      if (row == col) continue;
      std::uint8_t value = matrix[row * n + col];
      if (value == 0) continue;
      for (unsigned j = 0; j < n; ++j) {
        matrix[row * n + j] ^= gf_mul(value, matrix[col * n + j]);
        inverse[row * n + j] ^= gf_mul(value, inverse[col * n + j]);
      }
    }
  }

  matrix = std::move(inverse);
  return true;
}

// Row (k + j) of the Cauchy coding matrix: 1 / (j XOR (m + column)).
std::uint8_t cauchy_entry(unsigned j, unsigned column, unsigned m) {
  return gf_div(1, static_cast<std::uint8_t>(j ^ (m + column)));
}

}  // namespace

Result<bool> fec_encode(Bytes& buffer, std::size_t unit_size, std::size_t stride, unsigned k,
                        unsigned m) {
  if (k == 0 || m == 0 || stride < unit_size) {
    return Error{ErrorCode::invalid_argument, "invalid FEC parameters"};
  }
  if (buffer.size() < stride * (k + m)) {
    return Error{ErrorCode::invalid_argument, "FEC buffer is too small"};
  }

  for (unsigned j = 0; j < m; ++j) {
    std::uint8_t* coding = buffer.data() + stride * (k + j);
    std::memset(coding, 0, unit_size);
    for (unsigned column = 0; column < k; ++column) {
      std::uint8_t coefficient = cauchy_entry(j, column, m);
      const std::uint8_t* source = buffer.data() + stride * column;
      for (std::size_t b = 0; b < unit_size; ++b) {
        coding[b] ^= gf_mul(coefficient, source[b]);
      }
    }
  }
  return true;
}

Result<bool> fec_decode(Bytes& buffer, std::size_t unit_size, std::size_t stride, unsigned k,
                        unsigned m, std::span<const unsigned> erasures) {
  if (k == 0 || m == 0 || stride < unit_size) {
    return Error{ErrorCode::invalid_argument, "invalid FEC parameters"};
  }
  if (buffer.size() < stride * (k + m)) {
    return Error{ErrorCode::invalid_argument, "FEC buffer is too small"};
  }
  if (erasures.size() > m) {
    return Error{ErrorCode::protocol, "more erasures than parity units"};
  }

  std::vector<bool> erased(k + m, false);
  for (unsigned index : erasures) {
    if (index >= k + m) return Error{ErrorCode::invalid_argument, "erasure out of range"};
    erased[index] = true;
  }

  bool missing_source = false;
  for (unsigned i = 0; i < k; ++i) {
    if (erased[i]) missing_source = true;
  }
  if (!missing_source) return true;

  std::vector<unsigned> selected;
  for (unsigned i = 0; i < k + m; ++i) {
    if (!erased[i]) selected.push_back(i);
  }
  if (selected.size() < k) return Error{ErrorCode::protocol, "not enough units to recover"};
  selected.resize(k);

  std::vector<std::uint8_t> matrix(k * k, 0);
  for (unsigned row = 0; row < k; ++row) {
    unsigned unit = selected[row];
    if (unit < k) {
      matrix[row * k + unit] = 1;
    } else {
      unsigned j = unit - k;
      for (unsigned column = 0; column < k; ++column) {
        matrix[row * k + column] = cauchy_entry(j, column, m);
      }
    }
  }
  if (!invert(matrix, k)) return Error{ErrorCode::protocol, "FEC matrix is singular"};

  std::vector<std::uint8_t> recovered(k * unit_size, 0);
  for (std::size_t b = 0; b < unit_size; ++b) {
    for (unsigned row = 0; row < k; ++row) {
      std::uint8_t acc = 0;
      for (unsigned s = 0; s < k; ++s) {
        acc ^= gf_mul(matrix[row * k + s], buffer[selected[s] * stride + b]);
      }
      recovered[row * unit_size + b] = acc;
    }
  }

  for (unsigned i = 0; i < k; ++i) {
    if (!erased[i]) continue;
    std::memcpy(buffer.data() + stride * i, recovered.data() + i * unit_size, unit_size);
  }
  return true;
}

}  // namespace reflet
