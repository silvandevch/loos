/* CommonCrypto digests (MD5, SHA-1, SHA-256) with the CommonCrypto context layouts. Tools
 * (`sort -R` seeds, `ssh`, checksums) call these directly; the one-shot and streaming forms
 * share the same state. */
#include "prism.h"

typedef unsigned int u32;
typedef unsigned long long u64;

/* ---------------------------------------------------------------- SHA-256 */

typedef struct {
    u32 count[2];
    u32 hash[8];
    u32 wbuf[16];
} CC_SHA256_CTX;

static const u32 K256[64] = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
};

static u32 ror(u32 x, int n) { return (x >> n) | (x << (32 - n)); }

static void sha256_block(CC_SHA256_CTX *c, const unsigned char *p) {
    u32 w[64];
    for (int i = 0; i < 16; i++)
        w[i] = ((u32)p[i * 4] << 24) | ((u32)p[i * 4 + 1] << 16) | ((u32)p[i * 4 + 2] << 8) | p[i * 4 + 3];
    for (int i = 16; i < 64; i++) {
        u32 s0 = ror(w[i - 15], 7) ^ ror(w[i - 15], 18) ^ (w[i - 15] >> 3);
        u32 s1 = ror(w[i - 2], 17) ^ ror(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    u32 a = c->hash[0], b = c->hash[1], cc = c->hash[2], d = c->hash[3];
    u32 e = c->hash[4], f = c->hash[5], g = c->hash[6], h = c->hash[7];
    for (int i = 0; i < 64; i++) {
        u32 S1 = ror(e, 6) ^ ror(e, 11) ^ ror(e, 25);
        u32 ch = (e & f) ^ (~e & g);
        u32 t1 = h + S1 + ch + K256[i] + w[i];
        u32 S0 = ror(a, 2) ^ ror(a, 13) ^ ror(a, 22);
        u32 maj = (a & b) ^ (a & cc) ^ (b & cc);
        u32 t2 = S0 + maj;
        h = g; g = f; f = e; e = d + t1;
        d = cc; cc = b; b = a; a = t1 + t2;
    }
    c->hash[0] += a; c->hash[1] += b; c->hash[2] += cc; c->hash[3] += d;
    c->hash[4] += e; c->hash[5] += f; c->hash[6] += g; c->hash[7] += h;
}

int CC_SHA256_Init(CC_SHA256_CTX *c) {
    c->count[0] = c->count[1] = 0;
    c->hash[0] = 0x6a09e667; c->hash[1] = 0xbb67ae85; c->hash[2] = 0x3c6ef372; c->hash[3] = 0xa54ff53a;
    c->hash[4] = 0x510e527f; c->hash[5] = 0x9b05688c; c->hash[6] = 0x1f83d9ab; c->hash[7] = 0x5be0cd19;
    return 1;
}

int CC_SHA256_Update(CC_SHA256_CTX *c, const void *data, u32 len) {
    const unsigned char *p = data;
    u32 used = (c->count[0] >> 3) & 63;
    if ((c->count[0] += len << 3) < (len << 3)) c->count[1]++;
    c->count[1] += len >> 29;
    if (used) {
        u32 n = 64 - used;
        if (len < n) { memcpy((unsigned char *)c->wbuf + used, p, len); return 1; }
        memcpy((unsigned char *)c->wbuf + used, p, n);
        sha256_block(c, (unsigned char *)c->wbuf);
        p += n; len -= n;
    }
    while (len >= 64) { sha256_block(c, p); p += 64; len -= 64; }
    if (len) memcpy((unsigned char *)c->wbuf, p, len);
    return 1;
}

int CC_SHA256_Final(unsigned char *md, CC_SHA256_CTX *c) {
    unsigned char *p = (unsigned char *)c->wbuf;
    u32 used = (c->count[0] >> 3) & 63;
    u64 bits = ((u64)c->count[1] << 32) | c->count[0];
    p[used++] = 0x80;
    if (used > 56) {
        while (used < 64) p[used++] = 0;
        sha256_block(c, p);
        used = 0;
    }
    while (used < 56) p[used++] = 0;
    for (int i = 0; i < 8; i++) p[56 + i] = (unsigned char)(bits >> (56 - i * 8));
    sha256_block(c, p);
    for (int i = 0; i < 8; i++) {
        md[i * 4] = (unsigned char)(c->hash[i] >> 24);
        md[i * 4 + 1] = (unsigned char)(c->hash[i] >> 16);
        md[i * 4 + 2] = (unsigned char)(c->hash[i] >> 8);
        md[i * 4 + 3] = (unsigned char)c->hash[i];
    }
    return 1;
}

unsigned char *CC_SHA256(const void *data, u32 len, unsigned char *md) {
    CC_SHA256_CTX c;
    CC_SHA256_Init(&c);
    CC_SHA256_Update(&c, data, len);
    CC_SHA256_Final(md, &c);
    return md;
}

/* ---------------------------------------------------------------- MD5 */

typedef struct { u32 A, B, C, D, Nl, Nh, data[16]; int num; } CC_MD5_CTX;

static u32 rol(u32 x, int n) { return (x << n) | (x >> (32 - n)); }

static void md5_block(CC_MD5_CTX *c, const unsigned char *p) {
    static const u32 K[64] = {
        0xd76aa478,0xe8c7b756,0x242070db,0xc1bdceee,0xf57c0faf,0x4787c62a,0xa8304613,0xfd469501,
        0x698098d8,0x8b44f7af,0xffff5bb1,0x895cd7be,0x6b901122,0xfd987193,0xa679438e,0x49b40821,
        0xf61e2562,0xc040b340,0x265e5a51,0xe9b6c7aa,0xd62f105d,0x02441453,0xd8a1e681,0xe7d3fbc8,
        0x21e1cde6,0xc33707d6,0xf4d50d87,0x455a14ed,0xa9e3e905,0xfcefa3f8,0x676f02d9,0x8d2a4c8a,
        0xfffa3942,0x8771f681,0x6d9d6122,0xfde5380c,0xa4beea44,0x4bdecfa9,0xf6bb4b60,0xbebfbc70,
        0x289b7ec6,0xeaa127fa,0xd4ef3085,0x04881d05,0xd9d4d039,0xe6db99e5,0x1fa27cf8,0xc4ac5665,
        0xf4292244,0x432aff97,0xab9423a7,0xfc93a039,0x655b59c3,0x8f0ccc92,0xffeff47d,0x85845dd1,
        0x6fa87e4f,0xfe2ce6e0,0xa3014314,0x4e0811a1,0xf7537e82,0xbd3af235,0x2ad7d2bb,0xeb86d391,
    };
    static const int R[64] = {7,12,17,22,7,12,17,22,7,12,17,22,7,12,17,22,5,9,14,20,5,9,14,20,5,9,14,20,5,9,14,20,
                              4,11,16,23,4,11,16,23,4,11,16,23,4,11,16,23,6,10,15,21,6,10,15,21,6,10,15,21,6,10,15,21};
    u32 m[16];
    for (int i = 0; i < 16; i++)
        m[i] = (u32)p[i*4] | ((u32)p[i*4+1] << 8) | ((u32)p[i*4+2] << 16) | ((u32)p[i*4+3] << 24);
    u32 a = c->A, b = c->B, cc = c->C, d = c->D;
    for (int i = 0; i < 64; i++) {
        u32 f, g;
        if (i < 16) { f = (b & cc) | (~b & d); g = i; }
        else if (i < 32) { f = (d & b) | (~d & cc); g = (5 * i + 1) & 15; }
        else if (i < 48) { f = b ^ cc ^ d; g = (3 * i + 5) & 15; }
        else { f = cc ^ (b | ~d); g = (7 * i) & 15; }
        u32 t = d;
        d = cc;
        cc = b;
        b = b + rol(a + f + K[i] + m[g], R[i]);
        a = t;
    }
    c->A += a; c->B += b; c->C += cc; c->D += d;
}

int CC_MD5_Init(CC_MD5_CTX *c) {
    c->A = 0x67452301; c->B = 0xefcdab89; c->C = 0x98badcfe; c->D = 0x10325476;
    c->Nl = c->Nh = 0; c->num = 0;
    return 1;
}

int CC_MD5_Update(CC_MD5_CTX *c, const void *data, u32 len) {
    const unsigned char *p = data;
    u32 used = (u32)c->num;
    if ((c->Nl += len << 3) < (len << 3)) c->Nh++;
    c->Nh += len >> 29;
    if (used) {
        u32 n = 64 - used;
        if (len < n) { memcpy((unsigned char *)c->data + used, p, len); c->num = (int)(used + len); return 1; }
        memcpy((unsigned char *)c->data + used, p, n);
        md5_block(c, (unsigned char *)c->data);
        p += n; len -= n;
    }
    while (len >= 64) { md5_block(c, p); p += 64; len -= 64; }
    if (len) memcpy((unsigned char *)c->data, p, len);
    c->num = (int)len;
    return 1;
}

int CC_MD5_Final(unsigned char *md, CC_MD5_CTX *c) {
    unsigned char *p = (unsigned char *)c->data;
    u32 used = (u32)c->num;
    u32 bits = c->Nl;
    p[used++] = 0x80;
    if (used > 56) {
        while (used < 64) p[used++] = 0;
        md5_block(c, p);
        used = 0;
    }
    while (used < 56) p[used++] = 0;
    for (int i = 0; i < 4; i++) p[56 + i] = (unsigned char)(bits >> (i * 8));
    for (int i = 0; i < 4; i++) p[60 + i] = (unsigned char)(c->Nh >> (i * 8));
    md5_block(c, p);
    for (int i = 0; i < 4; i++) md[i] = (unsigned char)(c->A >> (i * 8));
    for (int i = 0; i < 4; i++) md[4 + i] = (unsigned char)(c->B >> (i * 8));
    for (int i = 0; i < 4; i++) md[8 + i] = (unsigned char)(c->C >> (i * 8));
    for (int i = 0; i < 4; i++) md[12 + i] = (unsigned char)(c->D >> (i * 8));
    return 1;
}

unsigned char *CC_MD5(const void *data, u32 len, unsigned char *md) {
    CC_MD5_CTX c;
    CC_MD5_Init(&c);
    CC_MD5_Update(&c, data, len);
    CC_MD5_Final(md, &c);
    return md;
}

/* ---------------------------------------------------------------- SHA-1 */

typedef struct { u32 h0, h1, h2, h3, h4; u32 Nl, Nh; u32 data[16]; u32 num; } CC_SHA1_CTX;

static void sha1_block(CC_SHA1_CTX *c, const unsigned char *p) {
    u32 w[80];
    for (int i = 0; i < 16; i++)
        w[i] = ((u32)p[i*4] << 24) | ((u32)p[i*4+1] << 16) | ((u32)p[i*4+2] << 8) | p[i*4+3];
    for (int i = 16; i < 80; i++) w[i] = rol(w[i-3] ^ w[i-8] ^ w[i-14] ^ w[i-16], 1);
    u32 a = c->h0, b = c->h1, cc = c->h2, d = c->h3, e = c->h4;
    for (int i = 0; i < 80; i++) {
        u32 f, k;
        if (i < 20) { f = (b & cc) | (~b & d); k = 0x5a827999; }
        else if (i < 40) { f = b ^ cc ^ d; k = 0x6ed9eba1; }
        else if (i < 60) { f = (b & cc) | (b & d) | (cc & d); k = 0x8f1bbcdc; }
        else { f = b ^ cc ^ d; k = 0xca62c1d6; }
        u32 t = rol(a, 5) + f + e + k + w[i];
        e = d; d = cc; cc = rol(b, 30); b = a; a = t;
    }
    c->h0 += a; c->h1 += b; c->h2 += cc; c->h3 += d; c->h4 += e;
}

int CC_SHA1_Init(CC_SHA1_CTX *c) {
    c->h0 = 0x67452301; c->h1 = 0xefcdab89; c->h2 = 0x98badcfe; c->h3 = 0x10325476; c->h4 = 0xc3d2e1f0;
    c->Nl = c->Nh = 0; c->num = 0;
    return 1;
}

int CC_SHA1_Update(CC_SHA1_CTX *c, const void *data, u32 len) {
    const unsigned char *p = data;
    u32 used = c->num;
    if ((c->Nl += len << 3) < (len << 3)) c->Nh++;
    c->Nh += len >> 29;
    if (used) {
        u32 n = 64 - used;
        if (len < n) { memcpy((unsigned char *)c->data + used, p, len); c->num = used + len; return 1; }
        memcpy((unsigned char *)c->data + used, p, n);
        sha1_block(c, (unsigned char *)c->data);
        p += n; len -= n;
    }
    while (len >= 64) { sha1_block(c, p); p += 64; len -= 64; }
    if (len) memcpy((unsigned char *)c->data, p, len);
    c->num = len;
    return 1;
}

int CC_SHA1_Final(unsigned char *md, CC_SHA1_CTX *c) {
    unsigned char *p = (unsigned char *)c->data;
    u32 used = c->num;
    u32 bits = c->Nl;
    p[used++] = 0x80;
    if (used > 56) {
        while (used < 64) p[used++] = 0;
        sha1_block(c, p);
        used = 0;
    }
    while (used < 56) p[used++] = 0;
    for (int i = 0; i < 4; i++) p[56 + i] = (unsigned char)(c->Nh >> (24 - i * 8));
    for (int i = 0; i < 4; i++) p[60 + i] = (unsigned char)(bits >> (24 - i * 8));
    sha1_block(c, p);
    for (int i = 0; i < 4; i++) md[i] = (unsigned char)(c->h0 >> (24 - i * 8));
    for (int i = 0; i < 4; i++) md[4 + i] = (unsigned char)(c->h1 >> (24 - i * 8));
    for (int i = 0; i < 4; i++) md[8 + i] = (unsigned char)(c->h2 >> (24 - i * 8));
    for (int i = 0; i < 4; i++) md[12 + i] = (unsigned char)(c->h3 >> (24 - i * 8));
    for (int i = 0; i < 4; i++) md[16 + i] = (unsigned char)(c->h4 >> (24 - i * 8));
    return 1;
}

unsigned char *CC_SHA1(const void *data, u32 len, unsigned char *md) {
    CC_SHA1_CTX c;
    CC_SHA1_Init(&c);
    CC_SHA1_Update(&c, data, len);
    CC_SHA1_Final(md, &c);
    return md;
}
