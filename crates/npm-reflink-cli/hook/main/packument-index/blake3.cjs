const PACKUMENT_INDEX_VERSION = 1;
const PACKUMENT_LRU_TOUCH_MS = 3_600_000;
const PACKUMENT_HYDRATE_THRESHOLD = 16;
const STANDIN_META = Symbol('npmReflinkStandInMeta');
const STANDIN_NEEDS_FULL = Symbol('npmReflinkStandInNeedsFull');
const indexedPackuments = new WeakMap();
let packumentIndexState = null;

const BLAKE3_IV = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
  0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);
const B3_OUT = new Uint32Array(8);
const B3_CV = new Uint32Array(8);
const B3_M = new Uint32Array(16);
const B3_PB = new Uint32Array(16);
const B3_STACK = new Uint32Array(54 * 8);

function blake3Compress(cv, cvOff, m, counterLo, counterHi, blockLen, flags, out, outOff) {
  let s0 = cv[cvOff];
  let s1 = cv[cvOff + 1];
  let s2 = cv[cvOff + 2];
  let s3 = cv[cvOff + 3];
  let s4 = cv[cvOff + 4];
  let s5 = cv[cvOff + 5];
  let s6 = cv[cvOff + 6];
  let s7 = cv[cvOff + 7];
  let s8 = 0x6a09e667;
  let s9 = 0xbb67ae85;
  let s10 = 0x3c6ef372;
  let s11 = 0xa54ff53a;
  let s12 = counterLo;
  let s13 = counterHi;
  let s14 = blockLen;
  let s15 = flags;
  let m0 = m[0];
  let m1 = m[1];
  let m2 = m[2];
  let m3 = m[3];
  let m4 = m[4];
  let m5 = m[5];
  let m6 = m[6];
  let m7 = m[7];
  let m8 = m[8];
  let m9 = m[9];
  let m10 = m[10];
  let m11 = m[11];
  let m12 = m[12];
  let m13 = m[13];
  let m14 = m[14];
  let m15 = m[15];

  for (let round = 0; round < 7; round += 1) {
    s0 = (s0 + s4 + m0) | 0; s12 ^= s0; s12 = (s12 >>> 16) | (s12 << 16);
    s8 = (s8 + s12) | 0; s4 ^= s8; s4 = (s4 >>> 12) | (s4 << 20);
    s0 = (s0 + s4 + m1) | 0; s12 ^= s0; s12 = (s12 >>> 8) | (s12 << 24);
    s8 = (s8 + s12) | 0; s4 ^= s8; s4 = (s4 >>> 7) | (s4 << 25);

    s1 = (s1 + s5 + m2) | 0; s13 ^= s1; s13 = (s13 >>> 16) | (s13 << 16);
    s9 = (s9 + s13) | 0; s5 ^= s9; s5 = (s5 >>> 12) | (s5 << 20);
    s1 = (s1 + s5 + m3) | 0; s13 ^= s1; s13 = (s13 >>> 8) | (s13 << 24);
    s9 = (s9 + s13) | 0; s5 ^= s9; s5 = (s5 >>> 7) | (s5 << 25);

    s2 = (s2 + s6 + m4) | 0; s14 ^= s2; s14 = (s14 >>> 16) | (s14 << 16);
    s10 = (s10 + s14) | 0; s6 ^= s10; s6 = (s6 >>> 12) | (s6 << 20);
    s2 = (s2 + s6 + m5) | 0; s14 ^= s2; s14 = (s14 >>> 8) | (s14 << 24);
    s10 = (s10 + s14) | 0; s6 ^= s10; s6 = (s6 >>> 7) | (s6 << 25);

    s3 = (s3 + s7 + m6) | 0; s15 ^= s3; s15 = (s15 >>> 16) | (s15 << 16);
    s11 = (s11 + s15) | 0; s7 ^= s11; s7 = (s7 >>> 12) | (s7 << 20);
    s3 = (s3 + s7 + m7) | 0; s15 ^= s3; s15 = (s15 >>> 8) | (s15 << 24);
    s11 = (s11 + s15) | 0; s7 ^= s11; s7 = (s7 >>> 7) | (s7 << 25);

    s0 = (s0 + s5 + m8) | 0; s15 ^= s0; s15 = (s15 >>> 16) | (s15 << 16);
    s10 = (s10 + s15) | 0; s5 ^= s10; s5 = (s5 >>> 12) | (s5 << 20);
    s0 = (s0 + s5 + m9) | 0; s15 ^= s0; s15 = (s15 >>> 8) | (s15 << 24);
    s10 = (s10 + s15) | 0; s5 ^= s10; s5 = (s5 >>> 7) | (s5 << 25);

    s1 = (s1 + s6 + m10) | 0; s12 ^= s1; s12 = (s12 >>> 16) | (s12 << 16);
    s11 = (s11 + s12) | 0; s6 ^= s11; s6 = (s6 >>> 12) | (s6 << 20);
    s1 = (s1 + s6 + m11) | 0; s12 ^= s1; s12 = (s12 >>> 8) | (s12 << 24);
    s11 = (s11 + s12) | 0; s6 ^= s11; s6 = (s6 >>> 7) | (s6 << 25);

    s2 = (s2 + s7 + m12) | 0; s13 ^= s2; s13 = (s13 >>> 16) | (s13 << 16);
    s8 = (s8 + s13) | 0; s7 ^= s8; s7 = (s7 >>> 12) | (s7 << 20);
    s2 = (s2 + s7 + m13) | 0; s13 ^= s2; s13 = (s13 >>> 8) | (s13 << 24);
    s8 = (s8 + s13) | 0; s7 ^= s8; s7 = (s7 >>> 7) | (s7 << 25);

    s3 = (s3 + s4 + m14) | 0; s14 ^= s3; s14 = (s14 >>> 16) | (s14 << 16);
    s9 = (s9 + s14) | 0; s4 ^= s9; s4 = (s4 >>> 12) | (s4 << 20);
    s3 = (s3 + s4 + m15) | 0; s14 ^= s3; s14 = (s14 >>> 8) | (s14 << 24);
    s9 = (s9 + s14) | 0; s4 ^= s9; s4 = (s4 >>> 7) | (s4 << 25);

    if (round < 6) {
      const t0 = m0; const t1 = m1; const t2 = m2; const t3 = m3;
      const t4 = m4; const t5 = m5; const t6 = m6; const t7 = m7;
      const t8 = m8; const t9 = m9; const t10 = m10; const t11 = m11;
      const t12 = m12; const t13 = m13; const t14 = m14; const t15 = m15;
      m0 = t2; m1 = t6; m2 = t3; m3 = t10; m4 = t7; m5 = t0; m6 = t4; m7 = t13;
      m8 = t1; m9 = t11; m10 = t12; m11 = t5; m12 = t9; m13 = t14; m14 = t15; m15 = t8;
    }
  }
  out[outOff] = s0 ^ s8;
  out[outOff + 1] = s1 ^ s9;
  out[outOff + 2] = s2 ^ s10;
  out[outOff + 3] = s3 ^ s11;
  out[outOff + 4] = s4 ^ s12;
  out[outOff + 5] = s5 ^ s13;
  out[outOff + 6] = s6 ^ s14;
  out[outOff + 7] = s7 ^ s15;
}

function blake3Base64(buf) {
  const len = buf.length;
  const compressChunk = (chunkOffset, chunkLen, chunkIndex, isRoot, out, outOff) => {
    B3_CV.set(BLAKE3_IV);
    const counterLo = chunkIndex >>> 0;
    const counterHi = Math.floor(chunkIndex / 0x100000000) >>> 0;
    const blocks = chunkLen === 0 ? 1 : (chunkLen + 63) >>> 6;
    for (let b = 0; b < blocks; b += 1) {
      const bOff = chunkOffset + (b << 6);
      const bLen = Math.min(64, chunkLen - (b << 6));
      B3_M.fill(0);
      const fullWords = bLen >>> 2;
      for (let w = 0; w < fullWords; w += 1) {
        const p = bOff + (w << 2);
        B3_M[w] = buf[p] | (buf[p + 1] << 8) | (buf[p + 2] << 16) | (buf[p + 3] << 24);
      }
      for (let i = fullWords << 2; i < bLen; i += 1) {
        B3_M[i >>> 2] |= buf[bOff + i] << ((i & 3) << 3);
      }
      let flags = 0;
      if (b === 0) flags |= 1;
      if (b === blocks - 1) {
        flags |= 2;
        if (isRoot) flags |= 8;
      }
      const isLastBlock = b === blocks - 1;
      blake3Compress(
        B3_CV,
        0,
        B3_M,
        counterLo,
        counterHi,
        bLen,
        flags,
        isLastBlock ? out : B3_CV,
        isLastBlock ? outOff : 0,
      );
    }
  };

  if (len <= 1024) {
    compressChunk(0, len, 0, true, B3_OUT, 0);
  } else {
    let stackLen = 0;
    let offset = 0;
    let chunkIndex = 0;
    while (offset < len) {
      const chunkLen = Math.min(1024, len - offset);
      const isLast = offset + chunkLen === len;
      compressChunk(offset, chunkLen, chunkIndex, false, B3_OUT, 0);
      offset += chunkLen;
      chunkIndex += 1;
      if (!isLast) {
        let total = chunkIndex;
        while ((total & 1) === 0) {
          stackLen -= 1;
          const off = stackLen * 8;
          for (let i = 0; i < 8; i += 1) {
            B3_PB[i] = B3_STACK[off + i];
            B3_PB[8 + i] = B3_OUT[i];
          }
          blake3Compress(BLAKE3_IV, 0, B3_PB, 0, 0, 64, 4, B3_OUT, 0);
          total >>>= 1;
        }
        B3_STACK.set(B3_OUT, stackLen * 8);
        stackLen += 1;
      } else {
        while (stackLen > 0) {
          stackLen -= 1;
          const off = stackLen * 8;
          for (let i = 0; i < 8; i += 1) {
            B3_PB[i] = B3_STACK[off + i];
            B3_PB[8 + i] = B3_OUT[i];
          }
          blake3Compress(BLAKE3_IV, 0, B3_PB, 0, 0, 64, stackLen === 0 ? 12 : 4, B3_OUT, 0);
        }
      }
    }
  }
  const out = Buffer.allocUnsafe(32);
  for (let i = 0; i < 8; i += 1) {
    out.writeUInt32LE(B3_OUT[i] >>> 0, i * 4);
  }
  return out.toString('base64');
}
