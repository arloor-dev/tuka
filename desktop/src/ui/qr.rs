use std::sync::Arc;

/// Pure-Rust ISO/IEC 18004 Byte-mode QR Code encoder (Error Correction Level L,
/// Versions 1..=14, up to 458 UTF-8 bytes) with minimal uncompressed PNG rendering
/// so GPUI displays a crisp single-element QR image with zero external crates.
#[derive(Debug, Clone)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }

    /// Encodes the QR matrix into an uncompressed RGB PNG with a 4-module quiet zone.
    pub fn to_png_bytes(&self, scale: usize) -> Vec<u8> {
        let scale = scale.max(1);
        let quiet = 4usize;
        let dim = (self.size + quiet * 2) * scale;
        let row_bytes = 1 + dim * 3; // filter byte (0) + RGB pixels
        let mut raw = Vec::with_capacity(row_bytes * dim);
        for py in 0..dim {
            raw.push(0); // PNG filter None
            let my = py / scale;
            for px in 0..dim {
                let mx = px / scale;
                let dark = mx >= quiet
                    && my >= quiet
                    && mx - quiet < self.size
                    && my - quiet < self.size
                    && self.get(mx - quiet, my - quiet);
                let c = if dark { 0x11u8 } else { 0xFFu8 };
                raw.push(c);
                raw.push(c);
                raw.push(c);
            }
        }
        encode_uncompressed_png(dim as u32, dim as u32, &raw)
    }

    pub fn to_gpui_image(&self, scale: usize) -> Arc<gpui::Image> {
        Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            self.to_png_bytes(scale),
        ))
    }
}

/// Version table for ECC Level L:
/// (version, total_codewords, ec_per_block, group1_blocks, group1_data, group2_blocks, group2_data)
const VERSION_L_SPECS: [(usize, usize, usize, usize, usize, usize, usize); 14] = [
    (1, 26, 7, 1, 19, 0, 0),
    (2, 44, 10, 1, 34, 0, 0),
    (3, 70, 15, 1, 55, 0, 0),
    (4, 100, 20, 1, 80, 0, 0),
    (5, 134, 26, 1, 108, 0, 0),
    (6, 172, 18, 2, 68, 0, 0),
    (7, 196, 20, 2, 78, 0, 0),
    (8, 242, 24, 2, 97, 0, 0),
    (9, 292, 30, 2, 116, 0, 0),
    (10, 346, 18, 2, 68, 2, 69),
    (11, 404, 20, 4, 81, 0, 0),
    (12, 466, 24, 2, 92, 2, 93),
    (13, 532, 26, 4, 107, 0, 0),
    (14, 581, 30, 3, 115, 1, 116),
];

const ALIGNMENT_POSITIONS: [&[usize]; 14] = [
    &[],
    &[6, 18],
    &[6, 22],
    &[6, 26],
    &[6, 30],
    &[6, 34],
    &[6, 22, 38],
    &[6, 24, 42],
    &[6, 26, 46],
    &[6, 28, 50],
    &[6, 30, 54],
    &[6, 32, 58],
    &[6, 34, 62],
    &[6, 26, 46, 66],
];

// Precomputed 15-bit format info for ECC Level L (bits 01) across masks 0..=7.
const FORMAT_INFO_L: [u16; 8] = [
    0x77C4, 0x72F3, 0x7DAA, 0x789D, 0x662F, 0x6318, 0x6C41, 0x6976,
];

// Precomputed 18-bit version info for versions 7..=14.
const VERSION_INFO_7_14: [u32; 8] = [
    0x07C94, 0x085BC, 0x09A99, 0x0A4D3, 0x0BBF6, 0x0C762, 0x0D847, 0x0E60D,
];

pub fn encode_qr(text: &str) -> Option<QrMatrix> {
    let data = text.as_bytes();
    let spec = VERSION_L_SPECS.iter().copied().find(|s| {
        let data_cap = s.3 * s.4 + s.5 * s.6;
        let len_bits = if s.0 <= 9 { 8 } else { 16 };
        let needed_bits = 4 + len_bits + data.len() * 8;
        needed_bits <= data_cap * 8
    })?;

    let (version, _total_cw, ec_per_block, g1_blocks, g1_data, g2_blocks, g2_data) = spec;
    let data_cap = g1_blocks * g1_data + g2_blocks * g2_data;

    // 1. Build bit stream: Byte mode indicator (0100) + length + payload + terminator + pad.
    let mut bits = Vec::with_capacity(data_cap * 8);
    push_bits(&mut bits, 0b0100, 4);
    let len_bits = if version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len() as u32, len_bits);
    for &b in data {
        push_bits(&mut bits, b as u32, 8);
    }
    let rem = data_cap * 8 - bits.len();
    push_bits(&mut bits, 0, rem.min(4));
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut codewords = Vec::with_capacity(data_cap);
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        codewords.push(byte);
    }
    let pad_bytes = [0xECu8, 0x11u8];
    let mut pad_idx = 0usize;
    while codewords.len() < data_cap {
        codewords.push(pad_bytes[pad_idx % 2]);
        pad_idx += 1;
    }

    // 2. Split into RS blocks & interleave data + ECC codewords.
    let mut blocks_data: Vec<Vec<u8>> = Vec::with_capacity(g1_blocks + g2_blocks);
    let mut blocks_ec: Vec<Vec<u8>> = Vec::with_capacity(g1_blocks + g2_blocks);
    let mut offset = 0usize;
    for _ in 0..g1_blocks {
        let slice = codewords[offset..offset + g1_data].to_vec();
        offset += g1_data;
        blocks_ec.push(rs_compute(&slice, ec_per_block));
        blocks_data.push(slice);
    }
    for _ in 0..g2_blocks {
        let slice = codewords[offset..offset + g2_data].to_vec();
        offset += g2_data;
        blocks_ec.push(rs_compute(&slice, ec_per_block));
        blocks_data.push(slice);
    }

    let max_data_len = g1_data.max(g2_data);
    let mut interleaved = Vec::with_capacity(spec.1);
    for i in 0..max_data_len {
        for blk in &blocks_data {
            if i < blk.len() {
                interleaved.push(blk[i]);
            }
        }
    }
    for i in 0..ec_per_block {
        for ec in &blocks_ec {
            interleaved.push(ec[i]);
        }
    }

    // 3. Place function patterns and data bits.
    let size = version * 4 + 17;
    let mut base = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    place_finder(&mut base, &mut is_func, size, 0, 0);
    place_finder(&mut base, &mut is_func, size, size - 7, 0);
    place_finder(&mut base, &mut is_func, size, 0, size - 7);

    // Timing patterns
    for i in 8..(size - 8) {
        let dark = i % 2 == 0;
        set_func(&mut base, &mut is_func, size, i, 6, dark);
        set_func(&mut base, &mut is_func, size, 6, i, dark);
    }

    // Alignment patterns
    let aligns = ALIGNMENT_POSITIONS[version - 1];
    for &cy in aligns {
        for &cx in aligns {
            let overlaps_finder = (cx <= 8 && cy <= 8)
                || (cx >= size - 9 && cy <= 8)
                || (cx <= 8 && cy >= size - 9);
            if overlaps_finder {
                continue;
            }
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let dark = dx.abs().max(dy.abs()) != 1;
                    set_func(
                        &mut base,
                        &mut is_func,
                        size,
                        (cx as i32 + dx) as usize,
                        (cy as i32 + dy) as usize,
                        dark,
                    );
                }
            }
        }
    }

    // Reserve format info & dark module.
    reserve_format_info(&mut base, &mut is_func, size);
    set_func(&mut base, &mut is_func, size, 8, size - 8, true);

    // Version info for versions >= 7.
    if version >= 7 {
        let vinfo = VERSION_INFO_7_14[version - 7];
        for i in 0..18 {
            let bit = ((vinfo >> i) & 1) != 0;
            let a = size - 11 + (i % 3);
            let b = i / 3;
            set_func(&mut base, &mut is_func, size, a, b, bit);
            set_func(&mut base, &mut is_func, size, b, a, bit);
        }
    }

    // Place data bits in upward/downward 2-column zig-zag.
    let mut bit_idx = 0usize;
    let total_bits = interleaved.len() * 8;
    let mut right = (size as i32) - 1;
    let mut upward = true;
    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                if is_func[y * size + x] {
                    continue;
                }
                let bit = if bit_idx < total_bits {
                    let b = interleaved[bit_idx / 8];
                    ((b >> (7 - (bit_idx % 8))) & 1) != 0
                } else {
                    false
                };
                base[y * size + x] = bit;
                bit_idx += 1;
            }
        }
        upward = !upward;
        right -= 2;
    }

    // 4. Pick the mask with the lowest penalty score.
    let mut best_modules = Vec::new();
    let mut best_penalty = usize::MAX;
    for (mask, &format_info) in FORMAT_INFO_L.iter().enumerate() {
        let mut candidate = base.clone();
        for y in 0..size {
            for x in 0..size {
                if !is_func[y * size + x] && mask_condition(mask, x, y) {
                    candidate[y * size + x] = !candidate[y * size + x];
                }
            }
        }
        write_format_info(&mut candidate, size, format_info);
        let score = penalty_score(&candidate, size);
        if score < best_penalty {
            best_penalty = score;
            best_modules = candidate;
        }
    }

    Some(QrMatrix {
        size,
        modules: best_modules,
    })
}

fn push_bits(out: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((val >> i) & 1) != 0);
    }
}

fn set_func(modules: &mut [bool], is_func: &mut [bool], size: usize, x: usize, y: usize, v: bool) {
    modules[y * size + x] = v;
    is_func[y * size + x] = true;
}

fn place_finder(modules: &mut [bool], is_func: &mut [bool], size: usize, ox: usize, oy: usize) {
    for dy in -1i32..=7 {
        for dx in -1i32..=7 {
            let x = ox as i32 + dx;
            let y = oy as i32 + dy;
            if x < 0 || y < 0 || x >= size as i32 || y >= size as i32 {
                continue;
            }
            let dark = if !(0..=6).contains(&dx) || !(0..=6).contains(&dy) {
                false
            } else {
                let d = (dx - 3).abs().max((dy - 3).abs());
                d != 2
            };
            set_func(modules, is_func, size, x as usize, y as usize, dark);
        }
    }
}

fn reserve_format_info(modules: &mut [bool], is_func: &mut [bool], size: usize) {
    for i in 0..9 {
        if i != 6 {
            set_func(modules, is_func, size, 8, i, false);
            set_func(modules, is_func, size, i, 8, false);
        }
    }
    for i in 0..8 {
        set_func(modules, is_func, size, size - 1 - i, 8, false);
        set_func(modules, is_func, size, 8, size - 1 - i, false);
    }
}

fn write_format_info(modules: &mut [bool], size: usize, bits: u16) {
    let get = |i: usize| -> bool { ((bits >> i) & 1) != 0 };
    // Copy 1 (around top-left finder)
    for i in 0..6 {
        modules[i * size + 8] = get(i);
    }
    modules[7 * size + 8] = get(6);
    modules[8 * size + 8] = get(7);
    modules[8 * size + 7] = get(8);
    for i in 9..15 {
        modules[8 * size + (14 - i)] = get(i);
    }
    // Copy 2 (top-right and bottom-left)
    for i in 0..8 {
        modules[8 * size + (size - 1 - i)] = get(i);
    }
    for i in 8..15 {
        modules[(size - 15 + i) * size + 8] = get(i);
    }
    modules[(size - 8) * size + 8] = true; // dark module
}

fn mask_condition(mask: usize, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => ((y / 2) + (x / 3)).is_multiple_of(2),
        5 => ((x * y) % 2) + ((x * y) % 3) == 0,
        6 => (((x * y) % 2) + ((x * y) % 3)).is_multiple_of(2),
        _ => (((x + y) % 2) + ((x * y) % 3)).is_multiple_of(2),
    }
}

fn penalty_score(modules: &[bool], size: usize) -> usize {
    let mut score = 0usize;
    // Rule 1: adjacent runs >= 5
    for y in 0..size {
        let mut run = 1usize;
        for x in 1..size {
            if modules[y * size + x] == modules[y * size + x - 1] {
                run += 1;
            } else {
                if run >= 5 {
                    score += run - 2;
                }
                run = 1;
            }
        }
        if run >= 5 {
            score += run - 2;
        }
    }
    for x in 0..size {
        let mut run = 1usize;
        for y in 1..size {
            if modules[y * size + x] == modules[(y - 1) * size + x] {
                run += 1;
            } else {
                if run >= 5 {
                    score += run - 2;
                }
                run = 1;
            }
        }
        if run >= 5 {
            score += run - 2;
        }
    }
    // Rule 2: 2x2 blocks
    for y in 0..(size - 1) {
        for x in 0..(size - 1) {
            let c = modules[y * size + x];
            if c == modules[y * size + x + 1]
                && c == modules[(y + 1) * size + x]
                && c == modules[(y + 1) * size + x + 1]
            {
                score += 3;
            }
        }
    }
    // Rule 4: balance of dark modules
    let dark = modules.iter().filter(|&&b| b).count();
    let total = size * size;
    let diff = (dark * 20).abs_diff(total * 10) / total;
    score += diff * 10;
    score
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            r ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D; // primitive poly x^8 + x^4 + x^3 + x^2 + 1
        }
        b >>= 1;
    }
    r
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for (i, &coeff) in poly.iter().enumerate() {
            next[i] ^= coeff;
            next[i + 1] ^= gf_mul(coeff, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_compute(data: &[u8], ec_len: usize) -> Vec<u8> {
    let generator = rs_generator(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for i in 0..ec_len {
            rem[i] ^= gf_mul(generator[i + 1], factor);
        }
    }
    rem
}

fn encode_uncompressed_png(width: u32, height: u32, raw_scanlines: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw_scanlines.len() + 128);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(2); // color type RGB
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    write_png_chunk(&mut out, b"IHDR", &ihdr);

    // Zlib stream with stored (uncompressed) DEFLATE blocks.
    let mut zlib = Vec::with_capacity(raw_scanlines.len() + 64);
    zlib.push(0x78); // CMF
    zlib.push(0x01); // FLG
    let mut offset = 0usize;
    while offset < raw_scanlines.len() {
        let end = (offset + 65535).min(raw_scanlines.len());
        let chunk = &raw_scanlines[offset..end];
        let is_final = end == raw_scanlines.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len = chunk.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
        offset = end;
    }
    let adler = adler32(raw_scanlines);
    zlib.extend_from_slice(&adler.to_be_bytes());
    write_png_chunk(&mut out, b"IDAT", &zlib);
    write_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_pairing_uri_and_valid_png_signature() {
        let uri = "tuka://connect?v=1&url=https%3A%2F%2Ftuka-home.arloor.com&token=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef&name=home-pc";
        let qr = encode_qr(uri).expect("should encode pairing URI");
        assert!(qr.size >= 37);
        // Top-left finder corners must be dark.
        assert!(qr.get(0, 0));
        assert!(qr.get(6, 0));
        assert!(qr.get(0, 6));
        assert!(qr.get(3, 3));
        assert!(!qr.get(1, 1));

        let png = qr.to_png_bytes(4);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert!(png.ends_with(b"IEND\xAE\x42\x60\x82"));
    }

    #[test]
    fn encodes_weixin_login_qr_url() {
        let url = "https://liteapp.weixin.qq.com/q/7GiQu1?qrcode=8f4c12a9e3d7b01234567890abcdef12&bot_type=3";
        let qr = encode_qr(url).expect("should encode Weixin login URL");
        assert!(qr.size >= 29);
        assert!(qr.get(0, 0));
    }
}
