/* Minimal OpenSSL EVP surface used by the vendored rpcrypt.c. */
#pragma once

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct evp_cipher_ctx_st {
  unsigned char key[16];
  unsigned char iv[16];
  int encrypt;
  int initialized;
  int padding;
} EVP_CIPHER_CTX;

typedef struct evp_cipher_st {
  int id;
} EVP_CIPHER;

typedef struct evp_md_st {
  int id;
} EVP_MD;

EVP_CIPHER_CTX *EVP_CIPHER_CTX_new(void);
void EVP_CIPHER_CTX_free(EVP_CIPHER_CTX *ctx);
const EVP_CIPHER *EVP_aes_128_cfb128(void);
const EVP_MD *EVP_sha256(void);

int EVP_EncryptInit_ex(EVP_CIPHER_CTX *ctx, const EVP_CIPHER *cipher, void *engine,
                       const unsigned char *key, const unsigned char *iv);
int EVP_DecryptInit_ex(EVP_CIPHER_CTX *ctx, const EVP_CIPHER *cipher, void *engine,
                       const unsigned char *key, const unsigned char *iv);
int EVP_CIPHER_CTX_set_padding(EVP_CIPHER_CTX *ctx, int padding);
int EVP_EncryptUpdate(EVP_CIPHER_CTX *ctx, unsigned char *out, int *out_len,
                      const unsigned char *in, int in_len);
int EVP_DecryptUpdate(EVP_CIPHER_CTX *ctx, unsigned char *out, int *out_len,
                      const unsigned char *in, int in_len);

#ifdef __cplusplus
}
#endif
