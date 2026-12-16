pub const LIMIT: usize = 100 << 20;
pub const HEADER: usize = 12;
use crate::repeat;
use crate::{fields, json, model, vocab};
const BLOCK: usize = 1 << 20;

fn period(d: &[u8]) -> usize {
    period_sample(d, 8192)
}

fn period_sample(d: &[u8], limit: usize) -> usize {
    let sample = &d[..d.len().min(limit)];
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
    let mut out = vec![18, common, 0];
    out.extend((count as u32).to_le_bytes());
    let mut encoded_values_len = None;
    if values.iter().all(|&v| v == values[0]) {
        out[2] |= 2;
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
                out[2] |= 4;
                encoded_values_len = Some(coded.len() as u32);
                values = coded;
            }
        }
    }
    if let Some(len) = encoded_values_len {
        out.extend(len.to_le_bytes());
    }
    out.extend(positions);
    out.extend(values);
    Some(out)
}

fn restore_mask(block: &[u8], n: usize) -> Option<Vec<u8>> {
    let common = *block.get(1)?;
    let flags = *block.get(2)?;
    let count = num(block.get(3..)?)?;
    if flags & !6 != 0 || (flags & 6 == 6) || count == 0 || count >= n.div_ceil(4) {
        return None;
    }
    let mut rest = block.get(7..)?;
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
    if i != count
        || values.len() != if flags & 4 != 0 { count } else { len }
        || (flags & 2 != 0 && values.iter().any(|&value| value != values[0]))
    {
        return None;
    }
    Some(out)
}

fn candidate(mode: u8, param: usize, buf: &[u8], best: usize) -> Option<Vec<u8>> {
    let limit = best.checked_sub(2)?;
    let payload = if mode == 16 {
        model::text_compact_encode(buf, limit)?
    } else if mode == 9 || mode == 10 {
        model::text_encode(buf, limit)?
    } else if mode == 25 {
        model::text_fast_encode(buf, limit)?
    } else if mode == 22 {
        model::run_encode(buf, 1, limit)?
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
    let trial = trial && d.len() <= 4 * BLOCK;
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
    let is_json = !binary && d.iter().take(128).any(|&b| b == b'{') && freq[b':' as usize] > 5;
    // Try the template before the repeat shortcut: repeated keys can obscure
    // a much shorter sequence of column values.
    if is_json {
        if let Some(buf) = json::transform(d) {
            if let Some(payload) = model::run_encode(&buf, 1, best.len().saturating_sub(5)) {
                best.clear();
                best.push(17);
                best.extend((buf.len() as u32).to_le_bytes());
                best.extend(payload);
            }
        }
    }
    if !binary && trial && (4096..=262_144).contains(&d.len()) {
        let sample = &d[..d.len().min(4096)];
        let letters = sample
            .iter()
            .filter(|&&b| b.is_ascii_alphabetic() || b >= 128)
            .count();
        let spaces = sample
            .iter()
            .filter(|&&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            .count();
        let text_like = letters * 2 >= sample.len() && spaces >= sample.len() / 100;
        if text_like {
            if let Some((stream, header)) = vocab::encode(d) {
                let coded = model::text_compact_encode(
                    &stream,
                    best.len().saturating_sub(header.len() + 10),
                );
                let (mode, payload) = match coded {
                    Some(payload) => (23, payload),
                    None => (24, stream),
                };
                if payload.len() + header.len() + 10 < best.len() {
                    best.clear();
                    best.push(mode);
                    best.extend((d.len() as u32).to_le_bytes());
                    best.extend((header.len() as u32).to_le_bytes());
                    best.extend(header);
                    best.extend(payload);
                }
            }
            let word_text = !d.contains(&b'{')
                && !d.contains(&b'[')
                && !d.contains(&b',')
                && !d.contains(&b';')
                && !d.contains(&b'|');
            if word_text {
                if let Some(tokens) =
                    repeat::encode_short(d).filter(|tokens| tokens.len() * 5 < d.len() * 4)
                {
                    let token_len = tokens.len();
                    let coded = model::text_compact_encode(&tokens, best.len().saturating_sub(9));
                    let (mode, payload) = match coded {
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
    }
    let short_repeat = !binary
        && trial
        && d.len() >= 4096
        && d.len() <= 262_144
        && !d.contains(&b'{')
        && !d.contains(&b'[')
        && !d.contains(&b',')
        && !d.contains(&b';')
        && !d.contains(&b'|');
    if let Some(tokens) = if short_repeat {
        repeat::encode_short(d)
    } else {
        repeat::encode(d)
    } {
        let reduced = tokens.len() * 4 < d.len() || (!trial && tokens.len() * 2 < d.len());
        let limit = tokens.len().min(best.len().saturating_sub(5));
        let compressed = model::run_encode(&tokens, 1, limit);
        let payload = compressed.as_deref().unwrap_or(&tokens);
        if payload.len() + 5 < best.len() {
            best.clear();
            best.push(match (short_repeat, compressed.is_some()) {
                (true, true) => 25,
                (true, false) => 26,
                (false, true) => 7,
                (false, false) => 8,
            });
            best.extend((tokens.len() as u32).to_le_bytes());
            best.extend_from_slice(payload);
        }
        if reduced || best.len() * 20 < d.len() {
            return best;
        }
    }
    if d.len() >= 8192 && rare * 20 < d.len() && !binary {
        return best;
    }
    let step = period(d);
    let record_step = if !binary && step == 1 && d.len() >= 4096 && d.len() <= 65_536 {
        period_sample(d, 1024)
    } else {
        step
    };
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
        let hit_limit = d.len() / 500;
        for a in d.windows(4) {
            let x = num(a).unwrap();
            let k = (x.wrapping_mul(2654435761) >> 16) & 65535;
            if seen[k] == x {
                hits += 1;
                // Once enough repeats are proven, later windows cannot change
                // this gate's decision or the selected compression methods.
                if hits >= hit_limit {
                    break;
                }
            }
            seen[k] = x
        }
        if hits < hit_limit {
            return best;
        }
    }
    let mut jobs = Vec::new();
    macro_rules! test {
        ($mode:expr, $param:expr, $buf:expr) => {
            jobs.push(($mode, $param, Some($buf)))
        };
    }
    let mut entropy_sum = 0usize;
    if d.len() >= 8192 {
        for &frequency in &freq {
            entropy_sum += frequency * frequency;
        }
    }
    let likely_high_entropy =
        d.len() >= 8192 && !is_json && entropy_sum * 256 < d.len() * d.len() * 3;
    if (trial || !binary || step == 1 || rare * 50 < d.len()) && !likely_high_entropy {
        jobs.push((3, step, None));
    }
    if !trial && d.len() >= 4096 && !binary && step == 1 {
        jobs.push((25, 1, None));
    } else if !binary && trial && record_step > 1 {
        jobs.push((3, record_step, None));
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
        let letters = freq[b'a' as usize..=b'z' as usize]
            .iter()
            .chain(&freq[b'A' as usize..=b'Z' as usize])
            .chain(&freq[128..])
            .sum::<usize>();
        let spaces = freq[b' ' as usize]
            + freq[b'\t' as usize]
            + freq[b'\r' as usize]
            + freq[b'\n' as usize];
        let compact_text = d.len() >= 4096 && letters * 2 >= d.len() && spaces >= d.len() / 100;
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
        let numbers_help = if digit_count > threshold {
            let mut digits = d.to_vec();
            if fields::numbers::<false>(&mut digits) > threshold {
                test!(12, 1, digits);
                true
            } else {
                false
            }
        } else {
            false
        };
        if !numbers_help && (!structured || json) && (!compact_text || json) {
            jobs.push((9, 1, None));
        }
    } else if !binary && trial && record_step > 1 {
        jobs.push((3, record_step, None));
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
            if aligned < 8 || aligned * 2 < nearby * 3 {
                continue;
            }
            let mut freq = [0usize; 256];
            let sampled_rows = rows.min(129);
            for row in 1..sampled_rows {
                let current = row * width;
                let previous = current - width;
                for column in 0..width {
                    freq[(d[current + column] ^ d[previous + column]) as usize] += 1;
                }
            }
            let sample_size = (sampled_rows - 1) * width;
            if *freq.iter().max().unwrap() * 3 < sample_size {
                continue;
            }
            record_widths.push((aligned * 1024 / (nearby + 1) + aligned * 2, width));
        }
    }
    // Keep concurrent model allocations capped: each adaptive predictor has
    // a sizable context table, so additional workers compete for memory/CPU.
    let workers = if trial && jobs.len() > 1 && d.len() >= 4096 {
        std::thread::available_parallelism().map_or(1, |p| p.get().min(2).min(jobs.len()))
    } else {
        1
    };
    let choose = |jobs: &[(u8, usize, Option<Vec<u8>>)]| {
        let mut winner = None;
        let mut limit = best.len();
        for &(m, p, ref b) in jobs {
            if let Some(block) = candidate(m, p, b.as_deref().unwrap_or(d), limit) {
                limit = block.len();
                winner = Some(block);
            }
        }
        winner
    };
    let winner = if workers > 1 {
        std::thread::scope(|s| {
            let mut chunks = jobs.chunks(jobs.len().div_ceil(workers));
            let last = chunks.next_back().unwrap();
            let threads: Vec<_> = chunks.map(|chunk| s.spawn(move || choose(chunk))).collect();
            let other = choose(last);
            threads
                .into_iter()
                .filter_map(|thread| thread.join().unwrap())
                .chain(other)
                .min_by_key(Vec::len)
        })
    } else {
        choose(&jobs)
    };
    if let Some(w) = winner.filter(|w| w.len() < best.len()) {
        best = w
    }
    record_widths.sort_unstable_by_key(|&(score, _)| std::cmp::Reverse(score));
    record_widths.truncate(1);
    for (_, width) in record_widths {
        if let Some(payload) = model::xor_records_encode(d, width, best.len().saturating_sub(2)) {
            if payload.len() + 2 < best.len() {
                best.clear();
                best.extend([22, width as u8]);
                best.extend(payload);
            }
        }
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
    if mode == 25 || mode == 26 {
        let len = num(block.get(1..)?)?;
        if len >= n {
            return None;
        }
        let tokens = if mode == 25 {
            let mut tokens = vec![0; len];
            model::run::<true>(&mut tokens, block.get(5..)?, 1)?;
            tokens
        } else {
            let tokens = block.get(5..)?;
            if tokens.len() != len {
                return None;
            }
            tokens.to_vec()
        };
        return repeat::decode_short(&tokens, n);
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
    if mode == 18 {
        return restore_mask(block, n);
    }
    if mode == 19 || mode == 21 || mode == 25 || mode == 26 {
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
        } else if mode == 25 {
            let mut tokens = vec![0; token_len];
            model::run::<true>(&mut tokens, payload, 1)?;
            tokens
        } else {
            if payload.len() != token_len {
                return None;
            }
            payload.to_vec()
        };
        return if mode == 19 || mode == 21 {
            repeat::decode_short(&tokens, n)
        } else {
            repeat::decode(&tokens, n)
        };
    }
    if mode == 22 {
        let width = *block.get(1)? as usize;
        if !(4..=64).contains(&width) || !n.is_multiple_of(width) {
            return None;
        }
        let mut buf = vec![0; n];
        model::run::<true>(&mut buf, block.get(2..)?, 1)?;
        for i in width..n {
            buf[i] ^= buf[i - width];
        }
        return Some(buf);
    }
    if mode == 23 || mode == 24 {
        let original_len = num(block.get(1..)?)?;
        let header_len = num(block.get(5..)?)?;
        if original_len != n || header_len > n {
            return None;
        }
        let header_end = 9usize.checked_add(header_len)?;
        let header = block.get(9..header_end)?;
        let payload = block.get(header_end..)?;
        let stream = if mode == 23 {
            if payload.len() >= n {
                return None;
            }
            let mut stream = vec![0; n];
            model::text_compact::<true>(&mut stream, payload)?;
            stream
        } else {
            if payload.len() >= n {
                return None;
            }
            payload.to_vec()
        };
        return vocab::restore(&stream, header, n);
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

#[cfg(test)]
mod tests {
    use super::{decode, sparse_mask};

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
}

pub fn pack(data: &[u8]) -> Vec<u8> {
    if data.is_empty() {
        return vec![0xa0];
    }
    if let [b] = data {
        return vec![0xa1, *b];
    }
    let crc = crc32fast::hash(data).to_le_bytes();
    if data.len() <= BLOCK {
        let block = encode(data, true);
        let mut out = Vec::new();
        if block.len() + 3 < data.len() {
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
    let trials = data.len() <= 4 * BLOCK;
    let chunks = data.chunks(BLOCK).collect::<Vec<_>>();
    let workers = if data.len() >= 4 * BLOCK
        && std::thread::available_parallelism().is_ok_and(|p| p.get() > 1)
    {
        2
    } else {
        1
    };
    let blocks = std::thread::scope(|scope| {
        let mut iter = chunks.chunks(chunks.len().div_ceil(workers));
        let last = iter.next_back().unwrap();
        let handles: Vec<_> = iter
            .map(|parts| {
                scope.spawn(move || {
                    parts
                        .iter()
                        .map(|part| encode(part, trials))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut result = handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        result.extend(last.iter().map(|part| encode(part, trials)));
        result
    });
    for block in blocks {
        out.extend((block.len() as u32).to_le_bytes());
        out.extend(block);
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
