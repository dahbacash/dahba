// Catering for different flavors
#pragma OPENCL EXTENSION cl_amd_media_ops : enable

#if __OPENCL_VERSION__ <= CL_VERSION_1_1
#define STATIC
#else
#define STATIC static
#endif
/* TYPES */

typedef uchar uint8_t;
typedef char int8_t;
typedef ushort uint16_t;
typedef short int16_t;
typedef uint uint32_t;
typedef int int32_t;
typedef ulong uint64_t;
typedef long int64_t;

/* TINY KECCAK */
/** libkeccak-tiny
 *
 * A single-file implementation of SHA-3 and SHAKE.
 *
 * Implementor: David Leon Gil
 * License: CC0, attribution kindly requested. Blame taken too,
 * but not liability.
 */

/******** The Keccak-f[1600] permutation ********/

/*** Constants. ***/
constant STATIC const uint8_t rho[24] = \
  { 1,  3,   6, 10, 15, 21,
    28, 36, 45, 55,  2, 14,
    27, 41, 56,  8, 25, 43,
    62, 18, 39, 61, 20, 44};
constant STATIC const uint8_t pi[24] = \
  {10,  7, 11, 17, 18, 3,
    5, 16,  8, 21, 24, 4,
   15, 23, 19, 13, 12, 2,
   20, 14, 22,  9, 6,  1};

constant STATIC const uint64_t RC[24] = \
  {1UL, 0x8082UL, 0x800000000000808aUL, 0x8000000080008000UL,
   0x808bUL, 0x80000001UL, 0x8000000080008081UL, 0x8000000000008009UL,
   0x8aUL, 0x88UL, 0x80008009UL, 0x8000000aUL,
   0x8000808bUL, 0x800000000000008bUL, 0x8000000000008089UL, 0x8000000000008003UL,
   0x8000000000008002UL, 0x8000000000000080UL, 0x800aUL, 0x800000008000000aUL,
   0x8000000080008081UL, 0x8000000000008080UL, 0x80000001UL, 0x8000000080008008UL};


/** Magic from fancyIX/sgminer-phi2-branch **/
#if defined(OPENCL_PLATFORM_AMD)
#pragma OPENCL EXTENSION cl_amd_media_ops : enable
#define dataType uint2
#define as_dataType as_uint2
static inline uint2 rol(const uint2 vv, const int r)
{
	if (r <= 32)
	{
		return amd_bitalign((vv).xy, (vv).yx, 32 - r);
	}
	else
	{
		return amd_bitalign((vv).yx, (vv).xy, 64 - r);
	}
}
#else
#define dataType ulong
#define as_dataType as_ulong
#define rol(x, s) (((x) << s) | ((x) >> (64 - s)))
#endif

/*** Helper macros to unroll the permutation. ***/
#define REPEAT6(e) e e e e e e
#define REPEAT24(e) REPEAT6(e e e e)
#define REPEAT23(e) REPEAT6(e e e) e e e e e
#define REPEAT5(e) e e e e e
#define FOR5(v, s, e) \
  v = 0;            \
  REPEAT5(e; v += s;)

/*** Keccak-f[1600] ***/
STATIC inline void keccakf(void *state) {
  dataType *a = (dataType *)state;
  dataType b[5] = {0};
  dataType t = 0, v = 0;
  uint8_t x, y;

#if defined(cl_amd_media_ops)
  #pragma unroll
#endif
  for (int i = 0; i < 23; i++) {
    // Theta
    FOR5(x, 1,
      b[x] = a[x] ^ a[x+5] ^ a[x+10] ^ a[x+15] ^ a[x+20];)

    v = b[4]; t = b[0];
    b[4] = b[4] ^ rol(b[1], 1);
    b[0] = b[0] ^ rol(b[2], 1);
    b[1] = b[1] ^ rol(b[3], 1);
    b[2] = b[2] ^ rol(v, 1);
    b[3] = b[3] ^ rol(t, 1);

    FOR5(x, 1,
      FOR5(y, 5, a[y + x] ^= b[(x + 4) % 5]; ))

    // Rho and pi
    t = a[1];
    x = 23;
    REPEAT23(a[pi[x]] = rol(a[pi[x-1]], rho[x]); x--; )
    a[pi[ 0]] = rol(        t, rho[ 0]);

    // Chi
    FOR5(y, 5, 
      v = a[y]; t = a[y+1];
      a[y  ] = bitselect(a[y  ] ^ a[y+2], a[y  ], a[y+1]);
      a[y+1] = bitselect(a[y+1] ^ a[y+3], a[y+1], a[y+2]);
      a[y+2] = bitselect(a[y+2] ^ a[y+4], a[y+2], a[y+3]);
      a[y+3] = bitselect(a[y+3] ^      v, a[y+3], a[y+4]);
      a[y+4] = bitselect(a[y+4] ^      t, a[y+4], v);
    )

    // Iota
    a[0] ^= as_dataType(RC[i]);
}
  /*******************************************************/
      // Theta
    FOR5(x, 1,
      b[x] = a[x] ^ a[x+5] ^ a[x+10] ^ a[x+15] ^ a[x+20];)

    v = b[4]; t = b[0];
    b[4] = b[4] ^ rol(b[1], 1);
    b[0] = b[0] ^ rol(b[2], 1);
    b[1] = b[1] ^ rol(b[3], 1);
    b[2] = b[2] ^ rol(v, 1);
    b[3] = b[3] ^ rol(t, 1);

    a[0] ^= b[4];
    a[1] ^= b[0]; a[6] ^= b[0];
    a[2] ^= b[1]; a[12] ^= b[1];
    a[3] ^= b[2]; a[18] ^= b[2];
    a[4] ^= b[3]; a[24] ^= b[3];

    // Rho and pi
    a[1]=rol(a[pi[22]], rho[23]);
    a[2]=rol(a[pi[16]], rho[17]);
    a[4]=rol(a[pi[10]], rho[11]);
    a[3]=rol(a[pi[ 4]], rho[ 5]);

    // Chi
    v = a[0];

    a[0] = bitselect(a[0] ^ a[2], a[0], a[1]); 
    a[1] = bitselect(a[1] ^ a[3], a[1], a[2]); 
    a[2] = bitselect(a[2] ^ a[4], a[2], a[3]); 
    a[3] = bitselect(a[3] ^    v, a[3], a[4]); 

    // Iota
    a[0] ^= as_dataType(RC[23]);
}

/******** The FIPS202-defined functions. ********/

/*** Some helper macros. ***/


#define P keccakf
#define Plen 200

constant const ulong powP[25] = { 0x113cff0da1f6d83dUL, 0x29bf8855b7027e3cUL, 0x1e5f2e720efb44d2UL, 0x1ba5a4a3f59869a0UL, 0x7b2fafca875e2d65UL, 0x4aef61d629dce246UL, 0x183a981ead415b10UL, 0x776bf60c789bc29cUL, 0xf8ebf13388663140UL, 0x2e651c3c43285ff0UL, 0x0f96070540f14a0aUL, 0x44e367875b299152UL, 0xec70f1a425b13715UL, 0xe6c85d8f82e9da89UL, 0xb21a601f85b4b223UL, 0x3485549064a36a46UL, 0x0f06dd1c7a2f851aUL, 0xc1a2021d563bb142UL, 0xba1de5e4451668e4UL, 0xd102574105095f8dUL, 0x89ca4e849bcecf4aUL, 0x48b09427a8742edbUL, 0xb1fcce9ce78b5272UL, 0x5d1129cf82afa5bcUL, 0x02b97c786f824383UL };

/** The sponge-based hash construction. **/
STATIC inline void hash(constant const ulong *initP, const ulong* in, ulong4* out) {
  private ulong a[25];
  // Xor in the last block.
  #pragma unroll
  for (size_t i = 0; i < 10; i++) a[i] = initP[i] ^ in[i];
  #pragma unroll
  for (size_t i = 10; i < 25; i++) a[i] = initP[i];
  // Apply P
  P(a);
  // Squeeze output.
  *out = ((ulong4 *)(a))[0];
}

/* BLAKE3 */
/* The last step of Dahba's proof of work: BLAKE3 of the 32-byte matrix product, keyed with
   "DahbaHeavyHash" (filled up with zeroes to 32 bytes). Kaspa hashes with cSHAKE256("HeavyHash") here.
   32 bytes are a single block of a single chunk, so the whole hash is one compression: the key as the
   chaining value, the input in the first eight message words, and the flags
   CHUNK_START | CHUNK_END | ROOT | KEYED_HASH. The seven rounds are written out with the message
   words already in their permuted places; words 8 to 15 are zero. */
#define B3_ROTR(x, n) rotate((uint)(x), (uint)(32 - (n)))
#define B3_G(a, b, c, d, mx, my) \
  a = a + b + (mx); d = B3_ROTR(d ^ a, 16); \
  c = c + d;        b = B3_ROTR(b ^ c, 12); \
  a = a + b + (my); d = B3_ROTR(d ^ a, 8);  \
  c = c + d;        b = B3_ROTR(b ^ c, 7);
#define B3_ROUND(w0, w1, w2, w3, w4, w5, w6, w7, w8, w9, w10, w11, w12, w13, w14, w15) \
  B3_G(v0, v4, v8,  v12, w0,  w1)  \
  B3_G(v1, v5, v9,  v13, w2,  w3)  \
  B3_G(v2, v6, v10, v14, w4,  w5)  \
  B3_G(v3, v7, v11, v15, w6,  w7)  \
  B3_G(v0, v5, v10, v15, w8,  w9)  \
  B3_G(v1, v6, v11, v12, w10, w11) \
  B3_G(v2, v7, v8,  v13, w12, w13) \
  B3_G(v3, v4, v9,  v14, w14, w15)

STATIC inline void dahba_heavy_hash(const ulong4 in, ulong4 *out) {
  const uint m0 = (uint)(in.x), m1 = (uint)(in.x >> 32);
  const uint m2 = (uint)(in.y), m3 = (uint)(in.y >> 32);
  const uint m4 = (uint)(in.z), m5 = (uint)(in.z >> 32);
  const uint m6 = (uint)(in.w), m7 = (uint)(in.w >> 32);

  // The key
  uint v0 = 0x62686144U, v1 = 0x61654861U, v2 = 0x61487976U, v3 = 0x00006873U;
  uint v4 = 0x00000000U, v5 = 0x00000000U, v6 = 0x00000000U, v7 = 0x00000000U;
  // The first four words of BLAKE3's IV
  uint v8 = 0x6A09E667U, v9 = 0xBB67AE85U, v10 = 0x3C6EF372U, v11 = 0xA54FF53AU;
  // Block counter (0, in two halves), block length (32), flags (1 | 2 | 8 | 16)
  uint v12 = 0, v13 = 0, v14 = 32, v15 = 27;

  B3_ROUND(m0, m1, m2, m3, m4, m5, m6, m7, 0, 0, 0, 0, 0, 0, 0, 0)
  B3_ROUND(m2, m6, m3, 0, m7, m0, m4, 0, m1, 0, 0, m5, 0, 0, 0, 0)
  B3_ROUND(m3, m4, 0, 0, 0, m2, m7, 0, m6, m5, 0, m0, 0, 0, 0, m1)
  B3_ROUND(0, m7, 0, 0, 0, m3, 0, 0, m4, m0, 0, m2, m5, 0, m1, m6)
  B3_ROUND(0, 0, 0, 0, 0, 0, 0, 0, m7, m2, m5, m3, m0, m1, m6, m4)
  B3_ROUND(0, 0, 0, m5, 0, 0, 0, m1, 0, m3, m0, 0, m2, m6, m4, m7)
  B3_ROUND(0, 0, m5, m0, m1, 0, 0, m6, 0, 0, m2, 0, m3, m4, m7, 0)

  out->x = (ulong)(v0 ^ v8)  | ((ulong)(v1 ^ v9)  << 32);
  out->y = (ulong)(v2 ^ v10) | ((ulong)(v3 ^ v11) << 32);
  out->z = (ulong)(v4 ^ v12) | ((ulong)(v5 ^ v13) << 32);
  out->w = (ulong)(v6 ^ v14) | ((ulong)(v7 ^ v15) << 32);
}

/* RANDOM NUMBER GENERATOR BASED ON MWC64X                          */
/* http://cas.ee.ic.ac.uk/people/dt10/research/rngs-gpu-mwc64x.html */

/*  Written in 2018 by David Blackman and Sebastiano Vigna (vigna@acm.org)

To the extent possible under law, the author has dedicated all copyright
and related and neighboring rights to this software to the public domain
worldwide. This software is distributed without any warranty.

See <http://creativecommons.org/publicdomain/zero/1.0/>. */


/* This is xoshiro256** 1.0, one of our all-purpose, rock-solid
   generators. It has excellent (sub-ns) speed, a state (256 bits) that is
   large enough for any parallel application, and it passes all tests we
   are aware of.

   For generating just floating-point numbers, xoshiro256+ is even faster.

   The state must be seeded so that it is not everywhere zero. If you have
   a 64-bit seed, we suggest to seed a splitmix64 generator and use its
   output to fill s. */

inline uint64_t rotl(const uint64_t x, int k) {
	return (x << k) | (x >> (64 - k));
}

inline uint64_t xoshiro256_next(global ulong4 *s) {
	const uint64_t result = rotl(s->y * 5, 7) * 9;

	const uint64_t t = s->y << 17;

	s->z ^= s->x;
	s->w ^= s->y;
	s->y ^= s->z;
	s->x ^= s->w;

	s->z ^= t;

	s->w = rotl(s->w, 45);

	return result;
}
/* KERNEL CODE */

typedef union _Hash {
  ulong4 hash;
  uchar bytes[32];
} Hash;

#define BLOCKDIM 1024
#define MATRIX_SIZE 64
#define HALF_MATRIX_SIZE 32
#define QUARTER_MATRIX_SIZE 16
#define HASH_HEADER_SIZE 72

#define RANDOM_TYPE_LEAN 0
#define RANDOM_TYPE_XOSHIRO 1

#define LT_U256(X,Y) (X.w != Y->w ? X.w < Y->w : X.z != Y->z ? X.z < Y->z : X.y != Y->y ? X.y < Y->y : X.x < Y->x)

#if defined(NVIDIA_CUDA) && (__COMPUTE_MAJOR__ > 6 || (__COMPUTE_MAJOR__ == 6 && __COMPUTE_MINOR__ >= 1))
#define amul4bit(X,Y,Z) _amul4bit((constant uint32_t*)(X), (private uint32_t*)(Y), (uint32_t *)(Z))
void STATIC inline _amul4bit(__constant uint32_t packed_vec1[32], uint32_t packed_vec2[32], uint32_t *ret) {
    // We assume each 32 bits have four values: A0 B0 C0 D0
    uint32_t res = 0;
    #pragma unroll
    for (int i=0; i<QUARTER_MATRIX_SIZE; i++) {
        asm("dp4a.u32.u32" " %0, %1, %2, %3;": "=r" (res): "r" (packed_vec1[i]), "r" (packed_vec2[i]), "r" (res));
    }
    *ret = res;
}
#elif (defined(OFFLINE) && (defined(__gfx906__) || defined(__gfx908__))) || defined(__gfx1011__) || defined(__gfx1012__) || defined(__gfx1030__) || defined(__gfx1031__) || defined(__gfx1032__) || defined(__gfx1034__)
#define amul4bit(X,Y,Z) _amul4bit((constant uint32_t*)(X), (private uint32_t*)(Y), (uint32_t *)(Z))
void STATIC inline _amul4bit(__constant uint32_t packed_vec1[32], uint32_t packed_vec2[32], uint32_t *ret) {
    // We assume each 32 bits have four values: A0 B0 C0 D0
    uint32_t res = 0;
#if defined(__FORCE_AMD_V_DOT8_U32_U4__)
    for (int i=0; i<8; i++) {
        __asm__("v_dot8_u32_u4" " %0, %1, %2, %3;": "=v" (res): "r" (packed_vec1[i]), "r" (packed_vec2[i]), "v" (res));
    }
#else
    for (int i=0; i<QUARTER_MATRIX_SIZE; i++) {
        __asm__("v_dot4_u32_u8" " %0, %1, %2, %3;": "=v" (res): "r" (packed_vec1[i]), "r" (packed_vec2[i]), "v" (res));
    }
#endif
    *ret = res;
}
#else
#define amul4bit(X,Y,Z) _amul4bit((constant uchar4*)(X), (private uchar4*)(Y), (uint32_t *)(Z))
void STATIC inline _amul4bit(__constant uchar4 packed_vec1[32], uchar4 packed_vec2[32], uint32_t *ret) {
    // We assume each 32 bits have four values: A0 B0 C0 D0
#if __FORCE_AMD_V_DOT8_U32_U4__ == 1
    uint32_t res = 0;
    __constant uchar4 *a4 = packed_vec1;
    uchar4 *b4 = packed_vec2;
    for (int i=0; i<8; i++) {
        res += ((a4[i].x>>0)&0xf)*((b4[i].x>>0)&0xf);
        res += ((a4[i].x>>4)&0xf)*((b4[i].x>>4)&0xf);
        res += ((a4[i].y>>0)&0xf)*((b4[i].y>>0)&0xf);
        res += ((a4[i].y>>4)&0xf)*((b4[i].y>>4)&0xf);
        res += ((a4[i].z>>0)&0xf)*((b4[i].z>>0)&0xf);
        res += ((a4[i].z>>4)&0xf)*((b4[i].z>>4)&0xf);
        res += ((a4[i].w>>0)&0xf)*((b4[i].w>>0)&0xf);
        res += ((a4[i].w>>4)&0xf)*((b4[i].w>>4)&0xf);
    }
    *ret = res;
#else
    ushort4 res = 0;
    for (int i=0; i<QUARTER_MATRIX_SIZE; i++) {
        res += convert_ushort4(packed_vec1[i])*convert_ushort4(packed_vec2[i]);
    }
    res.s01 = res.s01 + res.s23;
    *ret = res.s0 + res.s1;
#endif
}
#endif
#define SWAP4( x ) as_uint( as_uchar4( x ).wzyx )

kernel void heavy_hash(
    const ulong local_size,
    const ulong nonce_mask,
    const ulong nonce_fixed,
    __constant const ulong hash_header[9],
    __constant const uint8_t matrix[4096],
    __constant const ulong4 *target,
    const uint8_t random_type,
    global void * restrict random_state,
    volatile global uint64_t *final_nonce,
    volatile global ulong4 *final_hash
) {
    #if defined(PAL)
    int nonceId = get_group_id(0)*local_size + get_local_id(0);
    #else
    int nonceId = get_global_id(0);
    #endif

    private uint64_t nonce;
    switch (random_type){
      case RANDOM_TYPE_LEAN:
        // nonce = ((uint64_t *)random_state)[0] + nonceId;
        nonce = (((__global uint64_t *)random_state)[0]) ^ nonceId;
        break;
      case RANDOM_TYPE_XOSHIRO:
      default:
        nonce = xoshiro256_next(((global ulong4 *)random_state) + nonceId);
    }
    nonce = (nonce & nonce_mask) | nonce_fixed;

    int64_t buffer[10];

    // header
    #pragma unroll
    for(int i=0; i<9; i++) buffer[i] = hash_header[i];
    // data
    buffer[9] = nonce;

    Hash hash_, hash2_;
    hash(powP, (const ulong*)buffer, &hash_.hash);
    #if __FORCE_AMD_V_DOT8_U32_U4__ == 1
    #else
    private uchar hash_part[64];
    #if defined(NVIDIA_CUDA)
    #pragma unroll
    #endif
    for (int i=0; i<32; i++) {
         hash_part[2*i] = (hash_.bytes[i] & 0xF0) >> 4;
         hash_part[2*i+1] = hash_.bytes[i] & 0x0F;
    }
    #endif

    uint32_t product1, product2;
    #if defined(NVIDIA_CUDA) || defined(__FORCE_AMD_V_DOT8_U32_U4__)
    #pragma unroll
    #endif
    for (int rowId=0; rowId<32; rowId++){
    #if __FORCE_AMD_V_DOT8_U32_U4__ == 1
        amul4bit(matrix + 64*rowId, hash_.bytes, &product1);
        amul4bit(matrix + 64*rowId+32, hash_.bytes, &product2);
    #else
        amul4bit(matrix + 128*rowId, hash_part, &product1);
        amul4bit(matrix + 128*rowId+64, hash_part, &product2);
    #endif
        product1 >>= 10;
        product2 >>= 10;
//        hash2_.bytes[rowId] = hash_.bytes[rowId] ^ bitselect(product1, product2, 0x0000000FU);
        hash2_.bytes[rowId] = hash_.bytes[rowId] ^ ((uint8_t)((product1 << 4) | (uint8_t)(product2)));
    }
    dahba_heavy_hash(hash2_.hash, &hash_.hash);

    if (LT_U256(hash_.hash, target)){
        // final_nonce[0] is the answer and final_nonce[1] a flag; the host clears both before every run.
        // The first thread to take the flag writes its nonce (32-bit atomics are in every OpenCL since 1.1).
        if (atomic_cmpxchg((volatile __global int *)(final_nonce + 1), 0, 1) == 0) {
            final_nonce[0] = nonce;
        }
    }
    /*if (nonceId==1) {
        //printf("%lu: %lu < %lu: %d %d\n", nonce, ((uint64_t *)hash2_)[3], target[3], ((uint64_t *)hash_)[3] < target[3]);
        *final_nonce = nonce;
        for(int i=0;i<4;i++) final_hash[i] = ((uint64_t volatile *)hash_)[i];
    }*/
}
