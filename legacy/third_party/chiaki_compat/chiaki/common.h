/* Minimal compatibility definitions for the vendored rpcrypt.c.
 * Mirrors the types rpcrypt.c uses; enum values are protocol constants. */
#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define CHIAKI_EXPORT

typedef enum {
  CHIAKI_ERR_SUCCESS = 0,
  CHIAKI_ERR_UNKNOWN = 1,
  CHIAKI_ERR_INVALID_DATA = 2,
  CHIAKI_ERR_BUF_TOO_SMALL = 3,
  CHIAKI_ERR_MEMORY = 4
} ChiakiErrorCode;

typedef enum {
  CHIAKI_TARGET_PS4_UNKNOWN = 0,
  CHIAKI_TARGET_PS4_8 = 800,
  CHIAKI_TARGET_PS4_9 = 900,
  CHIAKI_TARGET_PS4_10 = 1000,
  CHIAKI_TARGET_PS5_UNKNOWN = 1000000,
  CHIAKI_TARGET_PS5_1 = 1000100
} ChiakiTarget;

static inline bool chiaki_target_is_unknown(ChiakiTarget target) {
  return target == CHIAKI_TARGET_PS5_UNKNOWN || target == CHIAKI_TARGET_PS4_UNKNOWN;
}

static inline bool chiaki_target_is_ps5(ChiakiTarget target) {
  return target >= CHIAKI_TARGET_PS5_UNKNOWN;
}
