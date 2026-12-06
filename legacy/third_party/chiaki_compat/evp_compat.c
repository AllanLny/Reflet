/* OpenSSL EVP/HMAC subset backed by macOS CommonCrypto.
 * Only what the vendored rpcrypt.c calls: AES-128-CFB128 and HMAC-SHA256. */
#include "openssl/evp.h"
#include "openssl/hmac.h"

#include <stdlib.h>
#include <string.h>

#if defined(__APPLE__)
#include <CommonCrypto/CommonCryptor.h>
#include <CommonCrypto/CommonHMAC.h>
#endif

static const EVP_CIPHER kCfb128 = {1};
static const EVP_MD kSha256 = {1};

EVP_CIPHER_CTX *EVP_CIPHER_CTX_new(void) {
  EVP_CIPHER_CTX *ctx = (EVP_CIPHER_CTX *)calloc(1, sizeof(EVP_CIPHER_CTX));
  return ctx;
}

void EVP_CIPHER_CTX_free(EVP_CIPHER_CTX *ctx) { free(ctx); }

const EVP_CIPHER *EVP_aes_128_cfb128(void) { return &kCfb128; }
const EVP_MD *EVP_sha256(void) { return &kSha256; }

static int evp_init(EVP_CIPHER_CTX *ctx, const unsigned char *key, const unsigned char *iv,
                    int encrypt) {
  if (!ctx) return 0;
  if (key) memcpy(ctx->key, key, 16);
  if (iv) memcpy(ctx->iv, iv, 16);
  ctx->encrypt = encrypt;
  ctx->initialized = 1;
  return 1;
}

int EVP_EncryptInit_ex(EVP_CIPHER_CTX *ctx, const EVP_CIPHER *cipher, void *engine,
                       const unsigned char *key, const unsigned char *iv) {
  (void)cipher;
  (void)engine;
  return evp_init(ctx, key, iv, 1);
}

int EVP_DecryptInit_ex(EVP_CIPHER_CTX *ctx, const EVP_CIPHER *cipher, void *engine,
                       const unsigned char *key, const unsigned char *iv) {
  (void)cipher;
  (void)engine;
  return evp_init(ctx, key, iv, 0);
}

int EVP_CIPHER_CTX_set_padding(EVP_CIPHER_CTX *ctx, int padding) {
  if (!ctx) return 0;
  ctx->padding = padding;
  return 1;
}

static int evp_update(EVP_CIPHER_CTX *ctx, unsigned char *out, int *out_len,
                      const unsigned char *in, int in_len) {
  if (!ctx || !ctx->initialized) return 0;
  if (out_len) *out_len = in_len;
#if defined(__APPLE__)
  CCCryptorRef cryptor = NULL;
  CCOperation op = ctx->encrypt ? kCCEncrypt : kCCDecrypt;
  if (CCCryptorCreateWithMode(op, kCCModeCFB, kCCAlgorithmAES, ccNoPadding, ctx->iv,
                              ctx->key, kCCKeySizeAES128, NULL, 0, 0, 0, &cryptor) !=
      kCCSuccess) {
    return 0;
  }
  size_t moved = 0;
  CCCryptorStatus status =
      CCCryptorUpdate(cryptor, in, (size_t)in_len, out, (size_t)in_len, &moved);
  CCCryptorRelease(cryptor);
  if (status != kCCSuccess) return 0;
  if (out_len) *out_len = (int)moved;
  return 1;
#else
  (void)in;
  (void)out;
  return 0;
#endif
}

int EVP_EncryptUpdate(EVP_CIPHER_CTX *ctx, unsigned char *out, int *out_len,
                      const unsigned char *in, int in_len) {
  return evp_update(ctx, out, out_len, in, in_len);
}

int EVP_DecryptUpdate(EVP_CIPHER_CTX *ctx, unsigned char *out, int *out_len,
                      const unsigned char *in, int in_len) {
  return evp_update(ctx, out, out_len, in, in_len);
}

unsigned char *HMAC(const EVP_MD *md, const void *key, int key_len, const unsigned char *data,
                    size_t data_len, unsigned char *out, unsigned int *out_len) {
  (void)md;
  if (out_len) *out_len = 32;
#if defined(__APPLE__)
  CCHmac(kCCHmacAlgSHA256, key, (size_t)key_len, data, data_len, out);
  return out;
#else
  (void)key;
  (void)data;
  (void)out;
  return NULL;
#endif
}
