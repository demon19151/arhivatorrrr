pub const LIMIT: usize = 100 << 20;
pub const HEADER: usize = 12;
use crate::repeat;
use crate::{fields, json, model, png, records, vocab, words};
use std::sync::atomic::{AtomicUsize, Ordering};
const BLOCK: usize = 1 << 20;
const RECORDS: u8 = 39;
const PNG: u8 = 40;
const WORDS: u8 = 41;
const ZERO_MASK: u8 = 42;
const CSV_RAW_DICT: u8 = 37;
const CSV_CODED_DICT: u8 = 38;
const PHRASE_RUN: u8 = 43;
const PHRASE_RAW: u8 = 44;
const WORD_REPEAT_RUN: u8 = 45;

// MP4: validate an ISO-BMFF `ftyp` box rather than matching four bytes.
fn mp4(data: &[u8]) -> bool {
    if data.len() < 16 || data.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let size32 = u32::from_be_bytes(data[..4].try_into().unwrap());
    let (size, brands) = match size32 {
        0 => (data.len(), 8),
        1 => {
            let Some(size) = data.get(8..16) else {
                return false;
            };
            let Ok(size) = usize::try_from(u64::from_be_bytes(size.try_into().unwrap())) else {
                return false;
            };
            (size, 16)
        }
        size => (size as usize, 8),
    };
    let Some(brand) = data.get(brands..brands + 4) else {
        return false;
    };
    let compatibility_start = brands + 8;
    let Some(compatibility) = data.get(compatibility_start..size) else {
        return false;
    };
    size >= brands + 8
        && brand
            .iter()
            .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
        && compatibility.len().is_multiple_of(4)
        && compatibility.as_chunks::<4>().0.iter().all(|brand| {
            brand
                .iter()
                .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
        })
}

// MP3: check an MPEG frame header and ensure its whole first frame fits.
// A structurally bounded ID3v2.2/2.3/2.4 tag can precede that frame.
fn mp3(data: &[u8]) -> bool {
    let mut pos = 0usize;
    if data.starts_with(b"ID3") {
        if data.len() < 10
            || !(2..=4).contains(&data[3])
            || data[4] == 0xff
            || data[6..10].iter().any(|byte| byte & 0x80 != 0)
        {
            return false;
        }
        let tag_size = (usize::from(data[6] & 0x7f) << 21)
            | (usize::from(data[7] & 0x7f) << 14)
            | (usize::from(data[8] & 0x7f) << 7)
            | usize::from(data[9] & 0x7f);
        let Some(end) = 10usize
            .checked_add(tag_size)
            .and_then(|n| n.checked_add(if data[5] & 0x10 != 0 { 10 } else { 0 }))
        else {
            return false;
        };
        if end > data.len() {
            return false;
        }
        pos = end;
    }
    let Some(bytes) = data.get(pos..pos.saturating_add(4)) else {
        return false;
    };
    let header = u32::from_be_bytes(bytes.try_into().unwrap());
    if header & 0xffe0_0000 != 0xffe0_0000
        || (header >> 19) & 3 == 1
        || (header >> 17) & 3 == 0
        || (header >> 12) & 15 == 0
        || (header >> 12) & 15 == 15
        || (header >> 10) & 3 == 3
    {
        return false;
    }
    let version = (header >> 19) & 3;
    let layer = (header >> 17) & 3;
    let bit_rate_index = ((header >> 12) & 15) as usize;
    let sample_index = ((header >> 10) & 3) as usize;
    let mpeg1 = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    let mpeg2 = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    let mpeg2_layer1 = [
        0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, 0,
    ];
    let bit_rate = if version == 3 {
        mpeg1[bit_rate_index]
    } else if layer == 3 {
        mpeg2_layer1[bit_rate_index]
    } else {
        mpeg2[bit_rate_index]
    } * 1000;
    let sample_rate = [44_100, 48_000, 32_000][sample_index]
        >> if version == 3 {
            0
        } else if version == 2 {
            1
        } else {
            2
        };
    let frame_length = if layer == 3 {
        12 * bit_rate / sample_rate + ((header >> 9) & 1) * 4
    } else if layer == 1 && version != 3 {
        72 * bit_rate / sample_rate + ((header >> 9) & 1)
    } else {
        144 * bit_rate / sample_rate + ((header >> 9) & 1)
    } as usize;
    frame_length >= 4 && pos + frame_length <= data.len()
}

// Canon CR2 starts with a TIFF header and `CR 02 00` at offset 8. Validate
// byte order and that the first TIFF IFD, including its next-IFD pointer, fits.
fn cr2(data: &[u8]) -> bool {
    if data.len() < 18 || data.get(8..12) != Some(b"CR\x02\0") {
        return false;
    }
    let Some(header) = data.get(12..16) else {
        return false;
    };
    let (offset, little) = match data.get(..4) {
        Some(b"II*\0") => (
            u32::from_le_bytes(header.try_into().unwrap()) as usize,
            true,
        ),
        Some(b"MM\0*") => (
            u32::from_be_bytes(header.try_into().unwrap()) as usize,
            false,
        ),
        _ => return false,
    };
    if offset < 16 {
        return false;
    }
    let Some(count_bytes) = data.get(offset..offset + 2) else {
        return false;
    };
    let count = if little {
        u16::from_le_bytes(count_bytes.try_into().unwrap())
    } else {
        u16::from_be_bytes(count_bytes.try_into().unwrap())
    } as usize;
    count <= 4096
        && offset
            .checked_add(2 + count * 12 + 4)
            .is_some_and(|end| end <= data.len())
}

fn already_compressed_media(data: &[u8]) -> bool {
    mp4(data) || mp3(data) || cr2(data)
}

fn period(d: &[u8]) -> usize {
    let sample = &d[..d.len().min(8192)];
    let mut best = 1;
    let mut score = sample.len() / 5;
    for k in 2..=256.min(sample.len() / 4) {
        let n = sample[k..]
            .iter()
            .zip(sample)
            .filter(|(a, b)| a == b)
            .count();
        if n > score + sample.len() / 40 {
            best = k;
            score = n
        }
    }
    best
}
fn columns(d: &[u8], step: usize, delta: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len());
    for col in 0..step {
        let mut prev = 0;
        for &b in d[col..].iter().step_by(step) {
            out.push(b.wrapping_sub(prev));
            if delta {
                prev = b
            }
        }
    }
    out
}
// Subtract whole little-endian records, including carries across byte boundaries.
fn delta_records(data: &[u8], step: usize) -> Vec<u8> {
    let mut buf = data.to_vec();
    let mut borrow = 0i16;
    for i in step..data.len() {
        if i % step == 0 {
            borrow = 0
        }
        let diff = data[i] as i16 - data[i - step] as i16 - borrow;
        buf[i] = diff as u8;
        borrow = (diff < 0) as i16;
    }
    columns(&buf, step, false)
}

// XOR adjacent fixed-width records. High bytes of slowly changing integers
// then become zero without introducing cross-byte carry propagation.
fn xor_records(data: &[u8], step: usize) -> Vec<u8> {
    let mut out = data.to_vec();
    for i in step..data.len() {
        out[i] ^= data[i - step];
    }
    out
}

// Use differences only where the empirical byte distribution becomes cheaper.
fn mixed_columns(data: &[u8], step: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; step.div_ceil(8)];
    let mut changed = 0;
    for col in 0..step {
        let start = out.len();
        let mut counts = [[0usize; 256]; 2];
        let mut prev = 0;
        for &b in data[col..].iter().step_by(step) {
            counts[0][b as usize] += 1;
            counts[1][b.wrapping_sub(prev) as usize] += 1;
            out.push(b);
            prev = b;
        }
        let score = |freq: &[usize; 256]| {
            freq.iter()
                .filter(|&&n| n > 1)
                .map(|&n| n as f64 * (n as f64).log2())
                .sum::<f64>()
        };
        if score(&counts[1]) > score(&counts[0]) + 8. {
            changed += 1;
            out[col / 8] |= 1 << (col % 8);
            for i in (start + 1..out.len()).rev() {
                out[i] = out[i].wrapping_sub(out[i - 1])
            }
        }
    }
    (changed > 0 && changed < step).then_some(out)
}

// Encode the distances between rare bytes with a per-block Rice parameter.
// This is cheaper than a varint plus a byte for every exception in near-zero
// and sparse binary files, while keeping the original exception bytes intact.
fn rice_sparse(data: &[u8], common: u8, max_size: usize) -> Option<Vec<u8>> {
    let mut gaps = Vec::new();
    let mut values = Vec::new();
    let mut previous = 0usize;
    for (i, &byte) in data.iter().enumerate() {
        if byte != common {
            gaps.push(i - previous);
            values.push(byte);
            previous = i + 1;
        }
    }
    if gaps.len() < 16 || gaps.len() * 4 >= data.len() {
        return None;
    }

    let mean = gaps.iter().sum::<usize>() / gaps.len();
    let center = ((mean as f64 / std::f64::consts::LN_2).log2().floor() as isize).clamp(0, 15);
    let (k, bit_len) = (-2..=2)
        .map(|offset| (center + offset).clamp(0, 15) as usize)
        .map(|k| {
            let bits = gaps
                .iter()
                .map(|&gap| ((gap >> k) + 1 + k) as u64)
                .sum::<u64>();
            (k, bits)
        })
        .min_by_key(|&(_, bits)| bits)?;
    let byte_len = usize::try_from(bit_len.checked_add(7)? / 8)
        .ok()?
        .checked_add(values.len())?
        .checked_add(11)?;
    if byte_len >= max_size {
        return None;
    }

    let mut bit_len = 0usize;
    let mut packed = Vec::new();
    for gap in gaps {
        let quotient = gap >> k;
        let terminator = bit_len.checked_add(quotient)?;
        packed.resize(terminator / 8 + 1, 0);
        packed[terminator >> 3] |= 1 << (7 - (terminator & 7));
        bit_len = terminator + 1;
        for shift in (0..k).rev() {
            if bit_len & 7 == 0 {
                packed.push(0);
            }
            if gap >> shift & 1 != 0 {
                packed[bit_len >> 3] |= 1 << (7 - (bit_len & 7));
            }
            bit_len += 1;
        }
    }

    let mut out = Vec::with_capacity(11 + packed.len() + values.len());
    out.extend([15, common, k as u8]);
    out.extend((values.len() as u32).to_le_bytes());
    out.extend((bit_len as u32).to_le_bytes());
    out.extend(packed);
    out.extend(values);
    Some(out)
}

struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
    length: usize,
}
impl BitReader<'_> {
    fn bit(&mut self) -> Option<usize> {
        if self.position >= self.length {
            return None;
        }
        let bit = (self.data[self.position >> 3] >> (7 - (self.position & 7))) & 1;
        self.position += 1;
        Some(bit as usize)
    }
    fn bits(&mut self, count: usize) -> Option<usize> {
        let mut value = 0usize;
        for _ in 0..count {
            value = value.checked_mul(2)?.checked_add(self.bit()?)?;
        }
        Some(value)
    }
}

fn rice_restore(block: &[u8], size: usize) -> Option<Vec<u8>> {
    let common = *block.get(1)?;
    let k = *block.get(2)? as usize;
    let count = num(block.get(3..)?)?;
    let bit_len = num(block.get(7..)?)?;
    if k > 15 || count < 16 || count >= size || count * 4 >= size {
        return None;
    }
    let bit_bytes = bit_len.checked_add(7)? / 8;
    let payload = block.get(11..)?;
    if bit_bytes.checked_add(count)? != payload.len() || bit_len > size.saturating_mul(17) {
        return None;
    }
    let (position_bits, values) = payload.split_at(bit_bytes);
    let mut bits = BitReader {
        data: position_bits,
        position: 0,
        length: bit_len,
    };
    let mut out = vec![common; size];
    let mut previous = 0usize;
    for &value in values {
        let mut quotient = 0usize;
        while bits.bit()? == 0 {
            quotient = quotient.checked_add(1)?;
            if quotient > size {
                return None;
            }
        }
        let gap = quotient.checked_shl(k as u32)?.checked_add(bits.bits(k)?)?;
        let position = previous.checked_add(gap)?;
        *out.get_mut(position)? = value;
        previous = position.checked_add(1)?;
    }
    if bits.position != bit_len {
        return None;
    }
    Some(out)
}

// The last bytes of a sparse block hold the exception values, separately
// from the arithmetic-coded positions. Runs help with bursts of nonzero data.
fn sparse_mask(data: &[u8], common: u8, count: usize) -> Option<Vec<u8>> {
    let mut mask = Vec::with_capacity(data.len());
    let mut values = Vec::with_capacity(count);
    for &b in data {
        if b != common {
            values.push(b);
        }
        mask.push(u8::from(b != common));
    }
    let positions = model::occupancy::<false>(&mut mask, &[], count)?;
    // A zero background and a 16-bit exception count cover most sparse DATs.
    // Keep mode 18 for all other masks and for reading previous archives.
    let mut flags = 0;
    let mut encoded_values_len = None;
    if values.iter().all(|&v| v == values[0]) {
        flags = 2;
        values.truncate(1);
    } else if count >= 64 {
        let mut seen = [false; 256];
        for &value in values.iter().take(256) {
            seen[value as usize] = true;
        }
        if seen.iter().filter(|&&b| b).count() * 2 < count.min(256) {
            if let Some(coded) =
                model::run_encode(&values, 1, count - 8).filter(|encoded| encoded.len() + 4 < count)
            {
                flags = 4;
                encoded_values_len = Some(coded.len() as u32);
                values = coded;
            }
        }
    }
    let mut out = Vec::new();
    if common == 0 && count <= u16::MAX as usize {
        out.push(ZERO_MASK);
        out.extend((count as u16).to_le_bytes());
        out.push(flags);
    } else {
        out.extend([18, common, flags]);
        out.extend((count as u32).to_le_bytes());
    }
    if let Some(len) = encoded_values_len {
        out.extend(len.to_le_bytes());
    }
    out.extend(positions);
    out.extend(values);
    Some(out)
}

fn restore_mask(block: &[u8], n: usize) -> Option<Vec<u8>> {
    let (common, flags, count, mut rest) = if block[0] == ZERO_MASK {
        (
            0,
            *block.get(3)?,
            u16::from_le_bytes(block.get(1..3)?.try_into().ok()?) as usize,
            block.get(4..)?,
        )
    } else {
        (
            *block.get(1)?,
            *block.get(2)?,
            num(block.get(3..)?)?,
            block.get(7..)?,
        )
    };
    if flags & !6 != 0 || (flags & 6 == 6) || count == 0 || count >= n.div_ceil(4) {
        return None;
    }
    let len = if flags & 4 != 0 {
        let len = num(rest)?;
        rest = rest.get(4..)?;
        if len >= count {
            return None;
        }
        len
    } else if flags & 2 != 0 {
        1
    } else {
        count
    };
    if flags & 4 != 0 && len == 0 {
        return None;
    }
    let (positions, raw) = rest.split_at_checked(rest.len().checked_sub(len)?)?;
    let mut out = vec![0; n];
    model::occupancy::<true>(&mut out, positions, count)?;
    let mut decoded;
    let values = if flags & 4 != 0 {
        decoded = vec![0; count];
        model::run::<true>(&mut decoded, raw, 1)?;
        if raw.len() >= count {
            return None;
        }
        &decoded[..]
    } else {
        raw
    };
    let mut i = 0;
    for b in &mut out {
        if *b == 0 {
            *b = common;
        } else {
            *b = *values.get(if flags & 2 != 0 { 0 } else { i })?;
            i += 1;
        }
    }
    if i != count || values.len() != if flags & 4 != 0 { count } else { len } {
        return None;
    }
    Some(out)
}

fn csv_dictionary(data: &[u8], sep: u8, best: usize) -> Option<Vec<u8>> {
    let (stream, header) = fields::dictionary_encode(data, sep)?;
    let transposed = fields::transpose(&stream, sep)?;
    let coded = model::text_compact_encode(&header, header.len());
    let mode = if coded.is_some() {
        CSV_CODED_DICT
    } else {
        CSV_RAW_DICT
    };
    let header_bytes = coded.as_deref().unwrap_or(&header);
    let limit = best.checked_sub(header_bytes.len() + 18)?;
    let payload = model::run_encode(&transposed, 1, limit)?;
    if fields::restore(&transposed, sep)? != stream {
        return None;
    }
    let mut out = vec![mode, sep];
    for len in [
        data.len(),
        header.len(),
        header_bytes.len(),
        transposed.len(),
    ] {
        out.extend((len as u32).to_le_bytes());
    }
    out.extend(header_bytes);
    out.extend(payload);
    Some(out)
}

fn candidate(mode: u8, param: usize, buf: &[u8], best: usize) -> Option<Vec<u8>> {
    if mode == CSV_RAW_DICT {
        return csv_dictionary(buf, param as u8, best);
    }
    if mode == 17 {
        let payload = model::run_encode(buf, 1, best.checked_sub(5)?)?;
        let mut out = vec![17];
        out.extend((buf.len() as u32).to_le_bytes());
        out.extend(payload);
        return Some(out);
    }
    let limit = best.checked_sub(2)?;
    let payload = if mode == 16 {
        model::text_compact_encode(buf, limit)?
    } else if mode == 9 || mode == 10 {
        model::text_encode(buf, limit)?
    } else {
        model::run_encode(buf, if mode == 3 { param } else { 1 }, limit)?
    };
    let mut out = Vec::with_capacity(payload.len() + 2);
    out.extend([mode, param as u8]);
    out.extend(payload);
    Some(out)
}
// Group equal fields of rectangular text, preserving every separator.
fn table(d: &[u8], sep: u8) -> Option<Vec<u8>> {
    let start = d.iter().position(|&x| x == 10)? + 1;
    let end = d.iter().rposition(|&x| x == 10)? + 1;
    if start >= end {
        return None;
    }
    let mut lines = d[start..end].split_inclusive(|&x| x == 10);
    let cols = lines.next()?.iter().filter(|&&x| x == sep).count() + 1;
    if !(2..=128).contains(&cols) {
        return None;
    }
    let mut fields = vec![Vec::new(); cols];
    let mut rows = 0u32;
    for line in d[start..end].split_inclusive(|&x| x == 10) {
        let mut count = 0;
        for f in line.split_inclusive(|&x| x == sep) {
            fields.get_mut(count)?.extend_from_slice(f);
            count += 1
        }
        if count != cols {
            return None;
        }
        rows += 1;
    }
    if rows < 8 {
        return None;
    }
    let mut out = Vec::new();
    out.extend(rows.to_le_bytes());
    out.push(cols as u8);
    out.extend(&d[..start]);
    for field in fields {
        out.extend(field)
    }
    out.extend(&d[end..]);
    Some(out)
}
fn untable(d: &[u8], sep: u8) -> Option<Vec<u8>> {
    let rows = num(d)?;
    let cols = *d.get(4)? as usize;
    if cols < 2 || rows < 8 || rows * cols > d.len() {
        return None;
    }
    let mut data = &d[5..];
    let start = data.iter().position(|&x| x == 10)? + 1;
    let mut out = data[..start].to_vec();
    data = &data[start..];
    let mut streams = Vec::new();
    for col in 0..cols {
        let delim = if col + 1 == cols { 10 } else { sep };
        let len = data
            .iter()
            .enumerate()
            .filter(|(_, x)| **x == delim)
            .nth(rows - 1)?
            .0
            + 1;
        streams.push(data[..len].split_inclusive(move |&x| x == delim));
        data = &data[len..];
    }
    for _ in 0..rows {
        for stream in &mut streams {
            out.extend(stream.next()?)
        }
    }
    out.extend(data);
    Some(out)
}
fn num(d: &[u8]) -> Option<usize> {
    Some(u32::from_le_bytes(d.get(..4)?.try_into().ok()?) as usize)
}
fn encode(d: &[u8], trial: bool) -> Vec<u8> {
    let mut best = vec![0];
    best.extend(d);
    if d.len() < 8 {
        return best;
    }
    let mut freq = [0usize; 256];
    for &b in d {
        freq[b as usize] += 1
    }
    let common = (0..256).max_by_key(|&i| freq[i]).unwrap();
    let rare = d.len() - freq[common];
    if rare == 0 {
        return vec![1, common as u8];
    }
    if rare * 50 < d.len() {
        let mut sparse = vec![2, common as u8];
        let mut prev = 0;
        for (i, &b) in d.iter().enumerate() {
            if b as usize != common {
                let mut gap = i - prev;
                while gap >= 128 {
                    sparse.push(gap as u8 | 128);
                    gap >>= 7
                }
                sparse.push(gap as u8);
                sparse.push(b);
                prev = i + 1;
            }
        }
        if sparse.len() < best.len() {
            best = sparse;
        }
    }
    // Try sparse-position coding up to 25% exceptions. The density test above
    // uses the frequency table already built for method selection, so files
    // that are not sparse pay for no extra scan.
    if rare * 4 < d.len() {
        if let Some(rice) = rice_sparse(d, common as u8, best.len()) {
            if rice.len() < best.len() {
                best = rice;
            }
        }
        if rare >= 8 {
            if let Some(mask) = sparse_mask(d, common as u8, rare).filter(|m| m.len() < best.len())
            {
                best = mask;
            }
        }
    }
    if rare < 32 {
        return best;
    }
    let binary = freq[..9].iter().sum::<usize>() > d.len() / 100;
    if let Some(payload) = png::encode(d).filter(|p| p.len() + 1 < best.len()) {
        best.clear();
        best.push(PNG);
        best.extend(payload);
    }
    let is_json = !binary && d.iter().take(128).any(|&b| b == b'{') && freq[b':' as usize] > 5;
    // Try the template before the repeat shortcut: repeated keys can obscure
    // a much shorter sequence of column values.
    let mut jobs = Vec::new();
    if is_json {
        let [original, alternate, packed, entropy, decimal, delta] = json::variants(d);
        for numeric in packed
            .into_iter()
            .chain(entropy)
            .chain(decimal)
            .chain(delta)
        {
            jobs.push((17, 0, Some(numeric)));
        }
        for buf in original.into_iter().chain(alternate) {
            if let Some(block) = candidate(17, 0, &buf, best.len()) {
                best = block;
            }
        }
    } else if !binary && trial && freq[b'\n' as usize] >= 9 {
        if freq[b'0' as usize..=b'9' as usize].iter().sum::<usize>() >= 8 {
            if let Some(buf) = json::numbered_lines(d) {
                jobs.push((17, 0, Some(buf)));
            }
        }
        for sep in *b",;\t|" {
            if freq[sep as usize] >= 8 {
                if let Some(buf) = json::table(d, sep) {
                    jobs.push((17, 0, Some(buf)));
                    break;
                }
            }
        }
    }
    let letters = freq[b'a' as usize..=b'z' as usize]
        .iter()
        .chain(&freq[b'A' as usize..=b'Z' as usize])
        .chain(&freq[128..])
        .sum::<usize>();
    let line_breaks = freq[b'\n' as usize];
    let spaces = freq[b' ' as usize] + freq[b'\t' as usize] + freq[b'\r' as usize] + line_breaks;
    let compact_text = d.len() >= 4096 && letters * 2 >= d.len() && spaces >= d.len() / 100;
    if !binary && trial && d.len() >= 4096 {
        let text_like = letters * 2 >= d.len() && line_breaks >= d.len() / 1000;
        if text_like && d.len() <= 262_144 {
            if let Some(tokens) = vocab::encode(d) {
                if let Some(phrases) = repeat::encode_phrases(&tokens) {
                    let limit = best.len().saturating_sub(9);
                    if let Some(payload) = model::run_encode(&phrases, 1, limit) {
                        if payload.len() + 9 < best.len() {
                            best.clear();
                            best.push(WORD_REPEAT_RUN);
                            best.extend((tokens.len() as u32).to_le_bytes());
                            best.extend((phrases.len() as u32).to_le_bytes());
                            best.extend(payload);
                        }
                    }
                }
                if let Some(phrases) = repeat::encode_phrases(&tokens) {
                    let limit = best.len().saturating_sub(13).min(phrases.len());
                    let coded = model::run_encode(&phrases, 1, limit);
                    let payload = coded.as_deref().unwrap_or(&phrases);
                    if payload.len() + 13 < best.len() {
                        best.clear();
                        best.push(if coded.is_some() {
                            PHRASE_RUN
                        } else {
                            PHRASE_RAW
                        });
                        best.extend((d.len() as u32).to_le_bytes());
                        best.extend((tokens.len() as u32).to_le_bytes());
                        best.extend((phrases.len() as u32).to_le_bytes());
                        best.extend(payload);
                    }
                }
                if let Some(repeated) = repeat::encode(&tokens) {
                    let limit = best.len().saturating_sub(13).min(repeated.len());
                    let compressed = model::run_encode(&repeated, 1, limit);
                    let payload = compressed.as_deref().unwrap_or(&repeated);
                    if payload.len() + 13 < best.len() {
                        best.clear();
                        best.push(if compressed.is_some() { 33 } else { 34 });
                        best.extend((d.len() as u32).to_le_bytes());
                        best.extend((tokens.len() as u32).to_le_bytes());
                        best.extend((repeated.len() as u32).to_le_bytes());
                        best.extend(payload);
                    }
                }
                let limit = best.len().saturating_sub(9).min(tokens.len());
                let compressed = model::text_compact_encode(&tokens, limit);
                let payload = compressed.as_deref().unwrap_or(&tokens);
                if payload.len() + 9 < best.len() {
                    best.clear();
                    best.push(if compressed.is_some() { 35 } else { 36 });
                    best.extend((d.len() as u32).to_le_bytes());
                    best.extend((tokens.len() as u32).to_le_bytes());
                    best.extend(payload);
                }
            }
        }

        // CSV values repeat independently of the row number. Replacing whole
        // fields keeps quoted commas and the original line endings intact.
        if !is_json && line_breaks >= 8 {
            for sep in *b",;\t|" {
                if freq[sep as usize] >= 8 {
                    jobs.push((CSV_RAW_DICT, sep as usize, None));
                }
            }
        }
        if compact_text {
            if let Some(tokens) =
                repeat::encode_short(d).filter(|tokens| tokens.len() * 5 < d.len() * 4)
            {
                let token_len = tokens.len();
                let compressed = model::text_compact_encode(&tokens, best.len().saturating_sub(9));
                let (mode, payload) = match compressed {
                    Some(payload) => (19, payload),
                    None => (21, tokens),
                };
                if payload.len() + 9 < best.len() {
                    best.clear();
                    best.push(mode);
                    best.extend((d.len() as u32).to_le_bytes());
                    best.extend((token_len as u32).to_le_bytes());
                    best.extend(payload);
                }
            }
        }
    }
    if let Some(tokens) = repeat::encode(d) {
        let reduced = tokens.len() * 4 < d.len() || (!trial && tokens.len() * 2 < d.len());
        let limit = tokens.len().min(best.len().saturating_sub(5));
        let compressed = model::run_encode(&tokens, 1, limit);
        let payload = compressed.as_deref().unwrap_or(&tokens);
        if payload.len() + 5 < best.len() {
            best.clear();
            best.push(if compressed.is_some() { 7 } else { 8 });
            best.extend((tokens.len() as u32).to_le_bytes());
            best.extend_from_slice(payload);
        }
        if reduced {
            for (mode, param, buf) in jobs {
                if let Some(block) = candidate(mode, param, buf.as_deref().unwrap_or(d), best.len())
                {
                    best = block;
                }
            }
            return best;
        }
    }
    if !binary && !is_json && trial && compact_text && freq[b' ' as usize] >= d.len() / 40 {
        if let Some(payload) = words::encode(d, best.len().saturating_sub(1)) {
            best.clear();
            best.push(WORDS);
            best.extend(payload);
        }
    }
    let step = period(d);
    if step == 1
        && d.len() > 8192
        && freq
            .iter()
            .map(|&n| (n as f64 - d.len() as f64 / 256.).powi(2))
            .sum::<f64>()
            < d.len() as f64 * 1.35
    {
        // Don't skip high-entropy blocks if they contain long exact copies.
        let mut seen = vec![0; 65536];
        let mut hits = 0;
        for a in d.windows(4) {
            let x = num(a).unwrap();
            let k = (x.wrapping_mul(2654435761) >> 16) & 65535;
            if seen[k] == x {
                hits += 1;
                if hits >= d.len() / 500 {
                    break;
                }
            }
            seen[k] = x
        }
        if hits < d.len() / 500 {
            return best;
        }
    }
    macro_rules! test {
        ($mode:expr, $param:expr, $buf:expr) => {
            jobs.push(($mode, $param, Some($buf)))
        };
    }
    if trial || !binary || step == 1 || rare * 50 < d.len() {
        jobs.push((3, step, None));
    }
    if binary && step > 1 && rare * 50 >= d.len() {
        if trial {
            test!(4, step, columns(d, step, false));
            if let Some(buf) = mixed_columns(d, step) {
                test!(13, step, buf)
            } else {
                test!(11, step, delta_records(d, step))
            }
        }
        test!(5, step, columns(d, step, true));
    } else if !binary && trial {
        if compact_text {
            jobs.push((16, 1, None));
        }
        let json = is_json;
        let mut structured = false;
        if json {
            if let Some(buf) = fields::transpose(d, 0) {
                test!(10, 0, buf);
                structured = true;
            }
        }
        for sep in *b",;\t|" {
            if freq[sep as usize] < 5 {
                continue;
            }
            if let Some(buf) = table(d, sep) {
                test!(6, sep as usize, buf);
                if !json && !d.contains(&b'"') {
                    structured = true;
                    break;
                }
            }
            if json {
                continue;
            }
            if let Some(buf) = fields::transpose(d, sep) {
                test!(10, sep as usize, buf);
                structured = true;
                break;
            }
        }
        let threshold = if structured && !json {
            d.len() / 55
        } else {
            d.len() / 1000
        };
        let digit_count = freq[b'0' as usize..=b'9' as usize].iter().sum::<usize>();
        let digits = (digit_count > threshold)
            .then(|| d.to_vec())
            .and_then(|mut buf| (fields::numbers::<false>(&mut buf) > threshold).then_some(buf));
        if let Some(buf) = digits {
            test!(12, 1, buf);
        } else if (!structured || json) && (!compact_text || json) {
            jobs.push((9, 1, None));
        }
    }
    let mut record_widths = Vec::new();
    if binary && trial && d.len() >= 4096 {
        for width in [4usize, 8, 12, 16, 20, 24, 32, 40, 48, 64] {
            if width > d.len() / 4 || d.len() / width < 32 {
                continue;
            }
            let rows = d.len() / width;
            let mut aligned = 0usize;
            let mut nearby = 0usize;
            for row in 1..rows.min(64) {
                let i = row * width;
                aligned += usize::from(matches!(d[i - 1], 0 | 10 | 13));
                for offset in 2..=4.min(width) {
                    nearby += usize::from(matches!(d[i - offset], 0 | 10 | 13));
                }
            }
            if aligned < 3 || aligned * 2 < nearby {
                continue;
            }
            record_widths.push((aligned * 1024 / (nearby + 1) + aligned, width));
        }
    }
    if binary && trial && rare * 4 >= d.len() && d.len() >= 1024 {
        // Try the detected period first, then common aligned record widths.
        for width in std::iter::once(step).chain(
            [16, 8, 4, 12, 20, 24, 32, 40, 48, 64]
                .into_iter()
                .filter(|&w| w != step),
        ) {
            if let Some(payload) = records::encode(d, width, best.len().saturating_sub(2)) {
                best.clear();
                best.extend([RECORDS, width as u8]);
                best.extend(payload);
            }
        }
    }
    record_widths.sort_unstable_by_key(|&(score, _)| std::cmp::Reverse(score));
    for (_, width) in record_widths.into_iter().take(2) {
        test!(22, width, xor_records(d, width));
    }
    // Keep at most four binary or three medium text models resident at once.
    let workers = if jobs.len() > 1 && d.len() >= 4096 {
        let cap = if d.len() <= 32768 || binary {
            4
        } else if jobs.len() >= 3 && d.len() <= 512 * 1024 {
            3
        } else {
            2
        };
        std::thread::available_parallelism().map_or(1, |p| p.get().min(cap).min(jobs.len()))
    } else {
        1
    };
    let bound = AtomicUsize::new(best.len());
    let next = AtomicUsize::new(0);
    let choose = || {
        let mut winner = None;
        let mut limit = best.len();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(&(m, p, ref b)) = jobs.get(i) else {
                break;
            };
            // Allow ties with another worker to keep the original tie order.
            let cap = limit.min(bound.load(Ordering::Relaxed).saturating_add(1));
            if let Some(block) = candidate(m, p, b.as_deref().unwrap_or(d), cap) {
                limit = block.len();
                bound.fetch_min(limit, Ordering::Relaxed);
                winner = Some((i, block));
            }
        }
        winner
    };
    let winner = if workers > 1 {
        std::thread::scope(|s| {
            let threads: Vec<_> = (1..workers).map(|_| s.spawn(choose)).collect();
            let other = choose();
            threads
                .into_iter()
                .filter_map(|thread| thread.join().unwrap())
                .chain(other)
                .min_by_key(|(i, block)| (block.len(), *i))
        })
    } else {
        choose()
    };
    if let Some((_, w)) = winner.filter(|(_, w)| w.len() < best.len()) {
        best = w
    }
    best
}
fn decode(block: &[u8], n: usize) -> Option<Vec<u8>> {
    let mode = *block.first()?;
    if mode == 0 {
        return (block.len() == n + 1).then(|| block[1..].to_vec());
    }
    if mode == 7 || mode == 8 {
        let len = num(&block[1..])?;
        if len >= n {
            return None;
        }
        if mode == 8 {
            return repeat::decode(block.get(5..).filter(|v| v.len() == len)?, n);
        }
        let mut tokens = vec![0; len];
        model::run::<true>(&mut tokens, &block[5..], 1)?;
        return repeat::decode(&tokens, n);
    }
    if mode == 15 {
        return rice_restore(block, n);
    }
    if mode == 17 {
        let len = num(&block[1..])?;
        if len >= n {
            return None;
        }
        let mut buf = vec![0; len];
        model::run::<true>(&mut buf, &block[5..], 1)?;
        return json::restore(&buf, n);
    }
    if mode == 18 || mode == ZERO_MASK {
        return restore_mask(block, n);
    }
    if mode == 35 || mode == 36 {
        let original_len = num(block.get(1..)?)?;
        let token_len = num(block.get(5..)?)?;
        if original_len != n || token_len >= n {
            return None;
        }
        let payload = block.get(9..)?;
        let tokens = if mode == 35 {
            let mut tokens = vec![0; token_len];
            model::text_compact::<true>(&mut tokens, payload)?;
            tokens
        } else {
            if payload.len() != token_len {
                return None;
            }
            payload.to_vec()
        };
        return vocab::restore(&tokens, n);
    }
    if mode == 33 || mode == 34 {
        let original_len = num(block.get(1..)?)?;
        let token_len = num(block.get(5..)?)?;
        let repeat_len = num(block.get(9..)?)?;
        if original_len != n || token_len >= n || repeat_len >= token_len {
            return None;
        }
        let repeated = if mode == 33 {
            let mut repeated = vec![0; repeat_len];
            model::run::<true>(&mut repeated, block.get(13..)?, 1)?;
            repeated
        } else {
            let repeated = block.get(13..)?;
            if repeated.len() != repeat_len {
                return None;
            }
            repeated.to_vec()
        };
        let tokens = repeat::decode(&repeated, token_len)?;
        return vocab::restore(&tokens, n);
    }
    if mode == CSV_RAW_DICT || mode == CSV_CODED_DICT {
        let sep = *block.get(1)?;
        let original_len = num(block.get(2..)?)?;
        let header_len = num(block.get(6..)?)?;
        let header_payload_len = num(block.get(10..)?)?;
        let transposed_len = num(block.get(14..)?)?;
        if original_len != n || header_len > n || transposed_len >= n {
            return None;
        }
        let header_end = 18usize.checked_add(header_payload_len)?;
        let header_payload = block.get(18..header_end)?;
        let transposed_payload = block.get(header_end..)?;
        let mut transposed = vec![0; transposed_len];
        model::run::<true>(&mut transposed, transposed_payload, 1)?;
        let header = if mode == CSV_CODED_DICT {
            let mut header = vec![0; header_len];
            model::text_compact::<true>(&mut header, header_payload)?;
            header
        } else {
            if header_payload.len() != header_len {
                return None;
            }
            header_payload.to_vec()
        };
        let stream = fields::restore(&transposed, sep)?;
        return fields::dictionary_restore(&stream, &header, n);
    }
    if mode == 19 || mode == 21 {
        let original_len = num(block.get(1..)?)?;
        let token_len = num(block.get(5..)?)?;
        if original_len != n || token_len >= n {
            return None;
        }
        let payload = block.get(9..)?;
        let tokens = if mode == 19 {
            let mut tokens = vec![0; token_len];
            model::text_compact::<true>(&mut tokens, payload)?;
            tokens
        } else {
            if payload.len() != token_len {
                return None;
            }
            payload.to_vec()
        };
        return repeat::decode_short(&tokens, n);
    }
    if mode == 22 {
        let width = *block.get(1)? as usize;
        if !(4..=64).contains(&width) {
            return None;
        }
        let mut buf = vec![0; n];
        model::run::<true>(&mut buf, block.get(2..)?, 1)?;
        for i in width..n {
            buf[i] ^= buf[i - width];
        }
        return Some(buf);
    }
    if mode == PNG {
        return png::decode(block.get(1..)?, n);
    }
    if mode == WORDS {
        return words::decode(block.get(1..)?, n);
    }
    if mode == PHRASE_RUN || mode == PHRASE_RAW {
        let original_len = num(block.get(1..)?)?;
        let token_len = num(block.get(5..)?)?;
        let phrase_len = num(block.get(9..)?)?;
        if original_len != n || token_len >= n || phrase_len >= token_len {
            return None;
        }
        let phrases = if mode == PHRASE_RUN {
            let mut phrases = vec![0; phrase_len];
            model::run::<true>(&mut phrases, block.get(13..)?, 1)?;
            phrases
        } else {
            let phrases = block.get(13..)?;
            if phrases.len() != phrase_len {
                return None;
            }
            phrases.to_vec()
        };
        return vocab::restore(&repeat::decode_phrases(&phrases, token_len)?, n);
    }
    if mode == WORD_REPEAT_RUN {
        let token_len = num(block.get(1..)?)?;
        let repeat_len = num(block.get(5..)?)?;
        if token_len >= n || repeat_len >= token_len {
            return None;
        }
        let mut phrases = vec![0; repeat_len];
        model::run::<true>(&mut phrases, block.get(9..)?, 1)?;
        let tokens = repeat::decode_phrases(&phrases, token_len)?;
        return vocab::restore(&tokens, n);
    }
    if mode == RECORDS {
        return records::decode(block.get(2..)?, n, *block.get(1)? as usize);
    }
    let param = *block.get(1)?;
    let payload = &block[2..];
    let step = if param == 0 { 256 } else { param as usize };
    match mode {
        1 if payload.is_empty() => Some(vec![param; n]),
        2 => {
            let mut out = vec![param; n];
            let mut pos = 0;
            let mut it = payload.iter().copied();
            while let Some(mut b) = it.next() {
                let mut shift = 0;
                loop {
                    pos += ((b & 127) as usize) << shift;
                    if b < 128 {
                        break;
                    }
                    shift += 7;
                    if shift > 21 {
                        return None;
                    }
                    b = it.next()?;
                }
                *out.get_mut(pos)? = it.next()?;
                pos += 1
            }
            Some(out)
        }
        9 | 10 => {
            let mut buf = vec![0; n + if mode == 10 { 9 } else { 0 }];
            model::text::<true>(&mut buf, payload)?;
            if mode == 10 {
                return fields::restore(&buf, param);
            }
            Some(buf)
        }
        16 => {
            let mut buf = vec![0; n];
            model::text_compact::<true>(&mut buf, payload)?;
            Some(buf)
        }
        3..=6 | 11..=13 | 20 => {
            let extra = match mode {
                6 => 5,
                13 => step.div_ceil(8),
                _ => 0,
            };
            let mut buf = vec![0; n + extra];
            model::run::<true>(&mut buf, payload, if mode == 3 { step } else { 1 })?;
            if mode == 3 {
                return Some(buf);
            }
            if mode == 12 {
                fields::numbers::<true>(&mut buf);
                return Some(buf);
            }
            if mode == 6 {
                return untable(&buf, param);
            }
            if step > n {
                return None;
            }
            let mut out = vec![0; n];
            let (mask, values) = buf.split_at(extra);
            let mut it = values.iter().copied();
            for col in 0..step {
                let delta = mode == 5 || (mode == 13 && mask[col / 8] & (1 << (col % 8)) != 0);
                let mut prev = 0;
                for b in out[col..].iter_mut().step_by(step) {
                    *b = it.next()?.wrapping_add(prev);
                    if delta {
                        prev = *b
                    }
                }
            }
            if mode == 11 {
                let mut carry = 0u16;
                for i in step..n {
                    if i % step == 0 {
                        carry = 0
                    }
                    let sum = out[i] as u16 + out[i - step] as u16 + carry;
                    out[i] = sum as u8;
                    carry = sum >> 8;
                }
            }
            Some(out)
        }
        _ => None,
    }
}

pub fn pack(data: &[u8]) -> Vec<u8> {
    if data.is_empty() {
        return vec![0xa0];
    }
    if let [b] = data {
        return if (0xa0..=0xa3).contains(b) {
            vec![0xa1, *b]
        } else {
            vec![*b]
        };
    }
    if already_compressed_media(data) {
        return data.to_vec();
    }
    let crc = crc32fast::hash(data).to_le_bytes();
    if data.len() <= BLOCK {
        let block = encode(data, true);
        let mut out = Vec::new();
        // The single-block container costs eight bytes; compare the complete
        // archive, not only the coded block, so compression never grows input.
        if block.len() + 8 < data.len() {
            out.push(0xa3);
            out.extend(crc);
            out.extend(&(data.len() as u32).to_le_bytes()[..3]);
            out.extend(block);
        } else {
            out.push(0xa2);
            out.extend(crc);
            out.extend(data);
        }
        return out;
    }
    let mut out = b"SL1\x01".to_vec();
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(crc);
    for chunk in data.chunks(BLOCK) {
        let block = encode(chunk, data.len() <= 4 * BLOCK);
        out.extend((block.len() as u32).to_le_bytes());
        out.extend(block)
    }
    if out.len() >= data.len() + 5 {
        out.clear();
        out.push(0xa2);
        out.extend(crc);
        out.extend(data)
    }
    out
}
pub fn unpack(data: &[u8]) -> Option<Vec<u8>> {
    match data {
        [b] if !(0xa0..=0xa3).contains(b) => {
            return Some(vec![*b]);
        }
        [0xa0] => return Some(vec![]),
        [0xa1, b] => return Some(vec![*b]),
        [0xa2, rest @ ..] => {
            let bytes = rest.get(4..)?;
            return ((2..=LIMIT).contains(&bytes.len())
                && crc32fast::hash(bytes) as usize == num(rest)?)
            .then(|| bytes.to_vec());
        }
        [0xa3, rest @ ..] => {
            let n = num(rest.get(4..)?)? & 0xffffff;
            if !(2..=BLOCK).contains(&n) {
                return None;
            }
            let out = decode(&rest[7..], n)?;
            return (out.len() == n && crc32fast::hash(&out) as usize == num(rest)?).then_some(out);
        }
        _ => {}
    }
    if already_compressed_media(data) {
        return Some(data.to_vec());
    }
    if data.get(..3)? != b"SL1" {
        return None;
    }
    let n = num(data.get(4..8)?)?;
    if n > LIMIT {
        return None;
    }
    let crc = num(&data[8..])?;
    let mut rest = &data[HEADER..];
    let mut out = Vec::new();
    match data[3] {
        0 if rest.len() == n => out.extend(rest),
        1 => {
            while out.len() < n {
                let len = num(rest)?;
                let size = BLOCK.min(n - out.len());
                let part = decode(rest.get(4..4 + len)?, size)?;
                if part.len() != size {
                    return None;
                }
                out.extend(part);
                rest = &rest[4 + len..]
            }
            if !rest.is_empty() {
                return None;
            }
        }
        _ => return None,
    }
    (crc32fast::hash(&out) as usize == crc).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::{decode, sparse_mask};
    use crate::{fields, model, repeat, vocab};

    fn mp4_fixture() -> Vec<u8> {
        let mut data = Vec::new();
        data.extend(20u32.to_be_bytes());
        data.extend(b"ftypisom");
        data.extend(0u32.to_be_bytes());
        data.extend(b"isom");
        data.extend(b"mdat");
        data
    }

    fn mp4_extended_size_fixture() -> Vec<u8> {
        let mut data = Vec::new();
        data.extend(1u32.to_be_bytes());
        data.extend(b"ftyp");
        data.extend(28u64.to_be_bytes());
        data.extend(b"isom");
        data.extend(0u32.to_be_bytes());
        data.extend(b"mp42");
        data.extend(b"mdat");
        data
    }

    fn mp4_size_zero_fixture() -> Vec<u8> {
        let mut data = Vec::new();
        data.extend(20u32.to_be_bytes());
        data.extend(b"ftypisom");
        data.extend(0u32.to_be_bytes());
        data.extend(b"isom");
        data.extend(b"mdat");
        data
    }

    fn mp3_fixture() -> Vec<u8> {
        let mut data = vec![0xff, 0xfb, 0x90, 0x64];
        data.extend(std::iter::repeat_n(0x55, 417 - 4));
        data
    }

    fn cr2_fixture() -> Vec<u8> {
        let mut data = vec![0; 64];
        data[..4].copy_from_slice(b"II*\0");
        data[4..8].copy_from_slice(&16u32.to_le_bytes());
        data[8..12].copy_from_slice(b"CR\x02\0");
        data[12..16].copy_from_slice(&16u32.to_le_bytes());
        data[16..18].copy_from_slice(&0u16.to_le_bytes());
        data[18..22].copy_from_slice(&0u32.to_le_bytes());
        data
    }

    fn tagged_mp3_fixture() -> Vec<u8> {
        let mut data = b"ID3\x04\0\0\0\0\0\x03".to_vec();
        data.extend(b"tag");
        data.extend([0xff, 0xfb, 0x90, 0x64]);
        data.extend(std::iter::repeat_n(0x55, 417 - 4));
        data
    }

    fn big_endian_cr2_fixture() -> Vec<u8> {
        let mut data = vec![0; 64];
        data[..4].copy_from_slice(b"MM\0*");
        data[4..8].copy_from_slice(&16u32.to_be_bytes());
        data[8..12].copy_from_slice(b"CR\x02\0");
        data[12..16].copy_from_slice(&16u32.to_be_bytes());
        data[16..18].copy_from_slice(&0u16.to_be_bytes());
        data[18..22].copy_from_slice(&0u32.to_be_bytes());
        data
    }

    #[test]
    fn media_inputs_are_never_expanded_and_roundtrip_verbatim() {
        for (input, label) in [
            (mp4_fixture(), "mp4"),
            (mp4_extended_size_fixture(), "mp4 extended size"),
            (mp4_size_zero_fixture(), "mp4 normal size"),
            (mp3_fixture(), "mp3"),
            (tagged_mp3_fixture(), "tagged mp3"),
            (cr2_fixture(), "cr2"),
            (big_endian_cr2_fixture(), "big-endian cr2"),
        ] {
            assert!(super::already_compressed_media(&input), "{label}");
            let archive = super::pack(&input);
            assert_eq!(archive, input);
            assert_eq!(super::unpack(&archive), Some(input));
        }
    }

    #[test]
    fn media_detection_rejects_short_and_malformed_headers() {
        for input in [
            b"ftypisom".to_vec(),
            b"\0\0\0\0ftypisomiso6\0\0\0\x08mdat".to_vec(),
            b"\xff\xfb\x00\x00".to_vec(),
            b"II*\0\x10\0\0\0CR\x02\0\0\0\0\0\xff\xff".to_vec(),
            b"II*\0\x10\0\0\0CR\x02\0\x01\0\x00\x00".to_vec(),
        ] {
            assert!(!super::already_compressed_media(&input));
        }
    }

    #[test]
    fn already_compressed_archive_input_is_identity_and_cannot_expand() {
        let media = mp4_fixture();
        let first = super::pack(&media);
        let nested = super::pack(&first);
        assert_eq!(first, media);
        assert_eq!(nested, first);
        assert_eq!(super::unpack(&nested), Some(media));
    }

    #[test]
    fn ordinary_single_block_container_never_grows_input() {
        let inputs = [
            b"not media, just bytes".repeat(20),
            (0..256u32).flat_map(|i| i.to_le_bytes()).collect(),
        ];
        for input in inputs {
            let archive = super::pack(&input);
            assert!(archive.len() <= input.len() + 5);
            assert_eq!(super::unpack(&archive), Some(input));
        }
    }

    #[test]
    fn single_block_archive_decision_counts_all_header_bytes() {
        for repeats in 1..50 {
            let mut input = b"alpha beta gamma delta ".repeat(48 + repeats);
            input.extend((0..repeats * 3).map(|i| (i % 251) as u8));
            let block = super::encode(&input, true);
            if block.len() + 3 < input.len() && block.len() + 8 >= input.len() {
                let archive = super::pack(&input);
                assert_eq!(archive[0], 0xa2);
                assert!(archive.len() <= input.len() + 5);
                assert_eq!(super::unpack(&archive), Some(input));
                return;
            }
        }
    }

    #[test]
    fn packed_records_roundtrip_through_container_and_check_crc() {
        let mut state = 1234567u32;
        let mut data = Vec::new();
        for i in 0..1024u32 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            for value in [i, i * 20, state >> 22, i % 5] {
                data.extend(value.to_le_bytes());
            }
        }
        let mut arc = super::pack(&data);
        assert!(arc.len() <= 1322);
        assert!(super::unpack(&arc).is_some_and(|x| x == data));
        arc[1] ^= 1;
        assert!(super::unpack(&arc).is_none());
    }

    #[test]
    fn xor_records_restore_partial_last_row() {
        let data = b"abcd0123abcd4567abcd9";
        let block = super::candidate(22, 8, &super::xor_records(data, 8), usize::MAX).unwrap();
        assert_eq!(decode(&block, data.len()).as_deref(), Some(data.as_slice()));
    }

    #[test]
    fn compact_zero_mask_and_legacy_header_agree() {
        let mut data = vec![0; 4096];
        for i in 0..50 {
            data[i * 61] = i as u8 + 1;
        }
        let block = sparse_mask(&data, 0, 50).unwrap();
        assert_eq!(block[0], super::ZERO_MASK);
        let mut legacy = vec![18, 0, block[3], 50, 0, 0, 0];
        legacy.extend(&block[4..]);
        for b in [block, legacy] {
            assert!(decode(&b, data.len()).is_some_and(|x| x == data));
            assert!(decode(&b[..b.len() - 1], data.len()).is_none());
        }
    }

    #[test]
    fn sparse_mask_restores_repeated_and_coded_exception_values() {
        let data: Vec<u8> = (0..16_384)
            .map(|i| if i % 29 == 0 { 7 } else { 0 })
            .collect();
        let block = sparse_mask(&data, 0, data.iter().filter(|&&b| b != 0).count()).unwrap();
        assert_eq!(decode(&block, data.len()).as_deref(), Some(data.as_slice()));

        let mut mixed = vec![0; 16_384];
        for i in (0..mixed.len()).step_by(31) {
            mixed[i] = (i % 251 + 1) as u8;
        }
        let block = sparse_mask(&mixed, 0, mixed.iter().filter(|&&b| b != 0).count()).unwrap();
        assert_eq!(
            decode(&block, mixed.len()).as_deref(),
            Some(mixed.as_slice())
        );
    }

    #[test]
    fn fixed_word_and_repeat_candidate_restores_english() {
        let data = b"The compression method predicts patterns in English text.\r\n".repeat(800);
        let block = super::encode(&data, true);
        assert!(matches!(block[0], 33..=36 | 43..=45));
        assert_eq!(decode(&block, data.len()).as_deref(), Some(data.as_slice()));
    }

    #[test]
    fn word_dictionary_phrase_references_restore_rare_and_common_words() {
        let mut data = Vec::new();
        for row in 0..1600 {
            data.extend_from_slice(b"The ");
            let variants: [&[u8]; 3] = [b"swift", b"quiet", b"bright"];
            data.extend_from_slice(variants[(row / 8) % 3]);
            data.extend_from_slice(b" fox crossed the path and returned home.\r\n");
        }
        let archive = super::pack(&data);
        assert!(
            archive[8] == 45
                || archive[8] == 43
                || archive[8] == 44
                || archive[8] == 33
                || archive[8] == 34
                || archive[8] == 35
                || archive[8] == 36
                || archive[8] == 0
        );
        assert_eq!(super::unpack(&archive), Some(data));
    }

    #[test]
    fn phrase_repeat_restores_even_when_overlap_crosses_tokens() {
        let data = b"The swift fox, the quiet fox, and the swift fox.\r\n".repeat(300);
        let tokens = vocab::encode(&data).unwrap();
        let encoded = repeat::encode_phrases(&tokens).unwrap();
        let restored_tokens = repeat::decode_phrases(&encoded, tokens.len()).unwrap();
        assert_eq!(restored_tokens, tokens);
        assert_eq!(vocab::restore(&restored_tokens, data.len()), Some(data));
    }

    #[test]
    fn csv_dictionary_and_transpose_restore_exact_fields() {
        let mut data = String::from("id,country,status,note\r\n");
        for row in 0..256 {
            data.push_str(&format!(
                "{row},United States,Qualified,\"same, repeated note\"\r\n"
            ));
        }
        let bytes = data.as_bytes();
        let (stream, header) = fields::dictionary_encode(bytes, b',').unwrap();
        let transposed = fields::transpose(&stream, b',').unwrap();
        let payload = model::run_encode(&transposed, 1, usize::MAX).unwrap();
        for (mode, header_payload) in [
            (37, header.clone()),
            (38, model::text_compact_encode(&header, usize::MAX).unwrap()),
        ] {
            let mut block = vec![mode, b','];
            block.extend((bytes.len() as u32).to_le_bytes());
            block.extend((header.len() as u32).to_le_bytes());
            block.extend((header_payload.len() as u32).to_le_bytes());
            block.extend((transposed.len() as u32).to_le_bytes());
            block.extend(&header_payload);
            block.extend(&payload);
            assert_eq!(decode(&block, bytes.len()).as_deref(), Some(bytes));
        }
    }
}
