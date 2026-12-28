//! `Sec-MS-GEC` token generation for Edge read-aloud TTS.
//!
//! Faithful port of the Android app's `tts/EdgeGec.java` (which itself mirrors
//! the algorithm used by edge-tts clients): a truncated SHA-256 over the
//! 5-minute Windows filetime window plus the public client token, followed by
//! the second-stage checksum. Every 32-bit operation wraps exactly like Java
//! `int` arithmetic; all values are kept as `u32` bit patterns.

const TRUSTED_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";

const INITIAL: [u32; 8] = [
    0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A,
    0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19,
];
const RESUME_STATE: [u32; 8] = [
    0xFD9FBEA2, 0x91243CE7, 0xBE499094, 0xCD2E1E0A,
    0x6C006F49, 0x04BD35AB, 0xFEB0A7E4, 0x03EFFBD2,
];
const SCHEDULE: [u32; 14] = [
    0xEB24BF9E, 0x1558691F, 0xA0C09EE2, 0x0CFA32BA, 0xA622EE8C,
    0xD1DD9491, 0xC0DD25A0, 0xF9E70AB6, 0xF0C31573, 0x7058CE4E,
    0x7188E606, 0x00E5AB33, 0xD258B060, 0x72766564,
];
const ROUNDS: [u32; 64] = [
    0x428A2F98, 0x71374491, 0xB5C0FBCF, 0xE9B5DBA5, 0x3956C25B, 0x59F111F1, 0x923F82A4, 0xAB1C5ED5,
    0xD807AA98, 0x12835B01, 0x243185BE, 0x550C7DC3, 0x72BE5D74, 0x80DEB1FE, 0x9BDC06A7, 0xC19BF174,
    0xE49B69C1, 0xEFBE4786, 0x0FC19DC6, 0x240CA1CC, 0x2DE92C6F, 0x4A7484AA, 0x5CB0A9DC, 0x76F988DA,
    0x983E5152, 0xA831C66D, 0xB00327C8, 0xBF597FC7, 0xC6E00BF3, 0xD5A79147, 0x06CA6351, 0x14292967,
    0x27B70A85, 0x2E1B2138, 0x4D2C6DFC, 0x53380D13, 0x650A7354, 0x766A0ABB, 0x81C2C92E, 0x92722C85,
    0xA2BFE8A1, 0xA81A664B, 0xC24B8B70, 0xC76C51A3, 0xD192E819, 0xD6990624, 0xF40E3585, 0x106AA070,
    0x19A4C116, 0x1E376C08, 0x2748774C, 0x34B0BCB5, 0x391C0CB3, 0x4ED8AA4A, 0x5B9CCA4F, 0x682E6FF3,
    0x748F82EE, 0x78A5636F, 0x84C87814, 0x8CC70208, 0x90BEFFFA, 0xA4506CEB, 0xBEF9A3F7, 0xC67178F2,
];
const COEFFICIENTS: [(u32, u32); 14] = [
    (0xE82E91B1, 0xB32700D0), (0x44DE24C6, 0x88DFF51D), (0x3BEB65BC, 0x29514038),
    (0xC89C5933, 0xB328CBDF), (0x8D1EC211, 0xD405B4D5), (0x314EF5D5, 0x26E55F3C),
    (0xE92491B1, 0x607801C6), (0xF0A5B9D5, 0x82B2C1FB), (0x06064CF3, 0xFA51A3DA),
    (0xDA79FA60, 0x207CC464), (0xBED20560, 0x3C3C74F3), (0x89F9C9F8, 0xD2D14B61),
    (0x35FA38C6, 0xBB04A2C1), (0xCB49E3C6, 0xC5626167),
];

fn ror(x: u32, n: u32) -> u32 { x.rotate_right(n) }
fn swap32(x: u32) -> u32 { x.rotate_right(16) }
fn s0(x: u32) -> u32 { ror(x, 7) ^ ror(x, 18) ^ (x >> 3) }
fn s1(x: u32) -> u32 { ror(x, 17) ^ ror(x, 19) ^ (x >> 10) }

fn read_be(bytes: &[u8], off: usize) -> u32 {
    ((bytes[off] as u32) << 24) | ((bytes[off + 1] as u32) << 16)
        | ((bytes[off + 2] as u32) << 8) | bytes[off + 3] as u32
}
fn read_le(bytes: &[u8], off: usize) -> u32 {
    ((bytes[off + 3] as u32) << 24) | ((bytes[off + 2] as u32) << 16)
        | ((bytes[off + 1] as u32) << 8) | bytes[off] as u32
}
fn add(a: u32, b: u32) -> u32 { a.wrapping_add(b) }
fn mul(a: u32, b: u32) -> u32 { a.wrapping_mul(b) }

fn expand(w: &mut [u32; 64], first: usize) {
    for i in first..64 {
        w[i] = add(add(add(s1(w[i - 2]), w[i - 7]), s0(w[i - 15])), w[i - 16]);
    }
}

fn compress(state: &mut [u32; 8], w: &[u32; 64], first: usize) {
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in first..64 {
        let k = if first == 14 && i == 14 { 0xC9DC06A7 } else { ROUNDS[i] };
        let t1 = add(add(add(add(h, ror(e, 6) ^ ror(e, 11) ^ ror(e, 25)), g ^ (e & (f ^ g))), k), w[i]);
        let t2 = add(
            ror(a, 2) ^ ror(a, 13) ^ ror(a, 22),
            (a & b) | (c & (a | b)),
        );
        h = g; g = f; f = e; e = add(d, t1); d = c; c = b; b = a; a = add(t1, t2);
    }
    let work = [a, b, c, d, e, f, g, h];
    for i in 0..8 {
        state[i] = add(if first == 14 { INITIAL[i] } else { state[i] }, work[i]);
    }
}

/// Windows filetime in 100ns ticks since 1601-01-01.
pub fn filetime_ticks() -> u64 {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    millis.wrapping_add(11_644_473_600_000).wrapping_mul(10_000)
}

/// Generate the 73-character `Sec-MS-GEC` value for a Windows filetime.
pub fn generate_token(file_time: u64) -> String {
    let file_time = file_time - file_time % 3_000_000_000;
    let bytes = format!("{file_time}{TRUSTED_TOKEN}").into_bytes();
    let len = bytes.len();
    let mut w = [0u32; 64];
    w[14] = ((bytes[0] as u32) << 16) | ((bytes[1] as u32) << 8) | bytes[2] as u32;
    w[15] = read_be(&bytes, 3);
    for i in 16..30 {
        let mut v = SCHEDULE[i - 16];
        if i - 2 >= 14 { v = add(v, s1(w[i - 2]) ^ if i == 16 { 0x000B92C0 } else { 0 }); }
        if i - 7 >= 14 { v = add(v, w[i - 7]); }
        if i - 15 >= 14 { v = add(v, s0(w[i - 15]) ^ if i == 29 { 0x059C0B80 } else { 0 }); }
        w[i] = v;
    }
    w[30] = add(add(add(add(add(s1(w[28]), w[23]), s0(w[15])), w[14]), 0xC9DC06A7), ROUNDS[14].wrapping_neg());
    expand(&mut w, 31);
    let mut state = RESUME_STATE;
    compress(&mut state, &w, 14);
    let mut padded = [0u8; 128];
    padded[..len - 7].copy_from_slice(&bytes[7..]);
    padded[len - 7] = 0x80;
    let total = ((len + 57 + 9 + 63) / 64) * 64 - 64;
    let bits = ((len + 57) as u64) * 8;
    for i in 0..8 {
        padded[total - 1 - i] = (bits >> (i * 8)) as u8;
    }
    let mut off = 0;
    while off < total {
        for i in 0..16 { w[i] = read_be(&padded, off + i * 4); }
        expand(&mut w, 16);
        compress(&mut state, &w, 0);
        off += 64;
    }
    let mut digest = [0u8; 32];
    for i in 0..32 {
        digest[i] = (state[i / 4] >> (24 - 8 * (i % 4))) as u8;
    }
    let ka = read_le(&digest, 0) | 1;
    let kb = read_le(&digest, 4) | 1;
    let factors = [mul(ka, 0x82893933), mul(kb, 0x82893933)];
    let mut terms = [0u32; 64];
    let mut offsets = [0u32; 64];
    let mut count = 14;
    for i in 0..14 {
        terms[i] = mul(COEFFICIENTS[i].0, factors[i % 2]);
        offsets[i] = COEFFICIENTS[i].1;
    }
    let mut input = [0u8; 128];
    input[1..1 + len].copy_from_slice(&bytes);
    let words = ((len + 1 + 7) / 8) * 2;
    for i in 0..words {
        let word = read_le(&input, i * 4);
        terms[count] = mul(word, if i % 2 != 0 { kb } else { ka });
        offsets[count] = mul(swap32(word), if i % 2 != 0 { 0xC31713DB } else { 0xEF0569FB });
        if i == 0 {
            terms[count] = add(terms[count], mul(0xF2F90B1A, factors[0]));
            offsets[count] = add(offsets[count], 0x0B1A0000);
        }
        count += 1;
    }
    let (mut swap_acc, mut swap_last, mut s, mut acc) = (0u32, 0u32, 0u32, 0u32);
    let mut i = 0;
    while i < count {
        let x = terms[i];
        let y = terms[i + 1];
        let t1 = swap32(add(offsets[i], x));
        let q1 = mul(t1, 0x76F50F34);
        swap_acc = add(swap_acc, add(mul(swap32(q1), 0xC3EFEA97), q1));
        let t2 = swap32(add(offsets[i + 1], y));
        let q2 = mul(t2, 0x1881CE3C);
        swap_last = add(mul(swap32(q2), 0x35BD1EC9), q2);
        swap_acc = add(swap_acc, swap_last);
        s = add(mul(s, ka), x);
        s = mul(swap32(s), 0xCF98B111);
        s = mul(swap32(s), 0x87085B9F);
        s = mul(swap32(s), 0x12CEB96D);
        s = mul(swap32(s), 0x257E1D83);
        acc = add(acc, s);
        let mut t = add(mul(s, kb), y);
        t = mul(swap32(t), 0xA27416F5);
        t = mul(swap32(t), 0xD38396FF);
        s = mul(swap32(mul(swap32(t), 0x7C932B89)), 0xBFA49F69);
        acc = add(acc, s);
        i += 2;
    }
    let cs = [swap_last ^ s, swap_acc ^ acc];
    let mut out = String::with_capacity(73);
    for i in 0..8 {
        out.push_str(&format!("{:02X}", (cs[i / 4] >> (8 * (i % 4))) as u8));
    }
    out.push('-');
    for b in digest { out.push_str(&format!("{b:02X}")); }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_stable_within_the_five_minute_window() {
        // Window-aligned Windows filetime (multiple of 3_000_000_000 ticks).
        let base = 133_899_999_000_000_000;
        let a = generate_token(base);
        assert_eq!(a, generate_token(base + 2_999_999_999));
        assert_ne!(a, generate_token(base + 3_000_000_000));
        assert_eq!(a.len(), 81);
        assert_eq!(&a[16..17], "-");
        assert!(a.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
    }

    #[test]
    fn known_token_vector() {
        // Reference value produced by the original Java implementation.
        assert_eq!(
            generate_token(133_900_000_000_000_000),
            "6C7B62FA25390D22-7CC60C222918454B4DD986529A7671F59161FCCFFF213F75F43200390BDCC94D"
        );
    }
}
