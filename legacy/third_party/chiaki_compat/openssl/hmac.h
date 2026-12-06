/* Minimal OpenSSL HMAC surface used by the vendored rpcrypt.c. */
#pragma once

#include <stddef.h>

#include "openssl/evp.h"

#ifdef __cplusplus
extern "C" {
#endif

unsigned char *HMAC(const EVP_MD *md, const void *key, int key_len, const unsigned char *data,
                    size_t data_len, unsigned char *out, unsigned int *out_len);

#ifdef __cplusplus
}
#endif
