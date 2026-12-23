//! AxiomOS Cryptographic Substrate — SHA-256 and Hex Encoding
//! Freestanding no_std implementation of FIPS PUB 180-4 Secure Hash Standard (SHA-256).

pub struct Sha256 {
    state: [u32; 8],
    count: u64,
    buffer: [u8; 64],
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5,
    0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
    0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
    0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
    0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3,
    0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5,
    0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    pub const fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            count: 0,
            buffer: [0u8; 64],
        }
    }

    fn transform(&mut self, data: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = ((data[i * 4] as u32) << 24)
                | ((data[i * 4 + 1] as u32) << 16)
                | ((data[i * 4 + 2] as u32) << 8)
                | (data[i * 4 + 3] as u32);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];
        let mut f = self.state[5];
        let mut g = self.state[6];
        let mut h = self.state[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    pub fn update(&mut self, input: &[u8]) {
        let idx = (self.count & 63) as usize;
        self.count += input.len() as u64;

        let mut input_offset = 0;
        let mut input_len = input.len();

        if idx > 0 {
            let left = 64 - idx;
            if input_len < left {
                self.buffer[idx..idx + input_len].copy_from_slice(&input[input_offset..]);
                return;
            }
            self.buffer[idx..64].copy_from_slice(&input[input_offset..input_offset + left]);
            let buf_copy = self.buffer;
            self.transform(&buf_copy);
            input_offset += left;
            input_len -= left;
        }

        while input_len >= 64 {
            let mut chunk = [0u8; 64];
            chunk.copy_from_slice(&input[input_offset..input_offset + 64]);
            self.transform(&chunk);
            input_offset += 64;
            input_len -= 64;
        }

        if input_len > 0 {
            self.buffer[0..input_len].copy_from_slice(&input[input_offset..]);
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.count * 8;
        let idx = (self.count & 63) as usize;

        self.buffer[idx] = 0x80;
        if idx + 1 > 56 {
            for b in &mut self.buffer[idx + 1..64] {
                *b = 0;
            }
            let buf_copy = self.buffer;
            self.transform(&buf_copy);
            for b in &mut self.buffer[..56] {
                *b = 0;
            }
        } else {
            for b in &mut self.buffer[idx + 1..56] {
                *b = 0;
            }
        }

        for i in 0..8 {
            self.buffer[56 + i] = ((bit_len >> ((7 - i) * 8)) & 0xFF) as u8;
        }
        let buf_copy = self.buffer;
        self.transform(&buf_copy);

        let mut digest = [0u8; 32];
        for i in 0..8 {
            digest[i * 4] = ((self.state[i] >> 24) & 0xFF) as u8;
            digest[i * 4 + 1] = ((self.state[i] >> 16) & 0xFF) as u8;
            digest[i * 4 + 2] = ((self.state[i] >> 8) & 0xFF) as u8;
            digest[i * 4 + 3] = (self.state[i] & 0xFF) as u8;
        }
        digest
    }
}

pub fn sha256_digest(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    hasher.finalize()
}

pub fn hex_encode(bytes: &[u8], out: &mut [u8]) -> usize {
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";
    let _len = core::cmp::min(bytes.len() * 2, out.len());
    let mut o = 0;
    for &b in bytes {
        if o + 2 > out.len() { break; }
        out[o] = HEX_CHARS[(b >> 4) as usize];
        out[o + 1] = HEX_CHARS[(b & 0x0F) as usize];
        o += 2;
    }
    o
}

pub fn hex_decode(hex: &[u8], out: &mut [u8]) -> usize {
    fn hex_val(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }

    let mut out_idx = 0;
    let mut i = 0;
    while i + 1 < hex.len() && out_idx < out.len() {
        if let (Some(h), Some(l)) = (hex_val(hex[i]), hex_val(hex[i + 1])) {
            out[out_idx] = (h << 4) | l;
            out_idx += 1;
        } else {
            break;
        }
        i += 2;
    }
    out_idx
}

/// Derives a 64-character hex Hardware/CPU key from CPUID leaves 0 and 1.
/// Used to bind the sovereign `genesis` account to the physical CPU/platform.
pub fn cpu_hardware_key(out_hex: &mut [u8; 64]) {
    let mut raw = [0u8; 32];

    #[cfg(target_arch = "x86_64")]
    unsafe {
        let mut eax0: u32;
        let mut ebx0: u32;
        let mut ecx0: u32;
        let mut edx0: u32;
        core::arch::asm!(
            "push rbx",
            "mov eax, 0",
            "cpuid",
            "mov {b:e}, ebx",
            "pop rbx",
            out("eax") eax0,
            b = out(reg) ebx0,
            out("ecx") ecx0,
            out("edx") edx0,
            options(nomem, preserves_flags),
        );

        let mut eax1: u32;
        let mut ebx1: u32;
        let mut ecx1: u32;
        let mut edx1: u32;
        core::arch::asm!(
            "push rbx",
            "mov eax, 1",
            "cpuid",
            "mov {b:e}, ebx",
            "pop rbx",
            out("eax") eax1,
            b = out(reg) ebx1,
            out("ecx") ecx1,
            out("edx") edx1,
            options(nomem, preserves_flags),
        );

        raw[0..4].copy_from_slice(&eax0.to_le_bytes());
        raw[4..8].copy_from_slice(&ebx0.to_le_bytes());
        raw[8..12].copy_from_slice(&ecx0.to_le_bytes());
        raw[12..16].copy_from_slice(&edx0.to_le_bytes());
        raw[16..20].copy_from_slice(&eax1.to_le_bytes());
        raw[20..24].copy_from_slice(&ebx1.to_le_bytes());
        raw[24..28].copy_from_slice(&ecx1.to_le_bytes());
        raw[28..32].copy_from_slice(&edx1.to_le_bytes());
    }

    let digest = sha256_digest(&raw);
    hex_encode(&digest, out_hex);
}
