pub const LIMIT: usize = 100 << 20;
pub const HEADER: usize = 12;
use crate::repeat;
use crate::{fields, model};
const BLOCK: usize = 1 << 20;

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

fn candidate(mode: u8, param: usize, mut buf: Vec<u8>) -> Vec<u8> {
    let payload = if mode == 9 || mode == 10 {
        model::text::<false>(&mut buf, &[])
    } else {
        model::run::<false>(&mut buf, &[], if mode == 3 { param } else { 1 })
    }
    .unwrap();
    let mut out = Vec::with_capacity(payload.len() + 2);
    out.extend([mode, param as u8]);
    out.extend(payload);
    out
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
        best = sparse;
        if rare < 32 {
            return best;
        }
    }
    let step = period(d);
    if let Some(tokens) = repeat::encode(d) {
        let reduced = tokens.len() * 4 < d.len() || (!trial && tokens.len() * 2 < d.len());
        let mut block = vec![7];
        block.extend((tokens.len() as u32).to_le_bytes());
        let mut buf = tokens;
        let compressed = model::run::<false>(&mut buf, &[], 1).unwrap();
        if compressed.len() < buf.len() {
            block.extend(compressed)
        } else {
            block[0] = 8;
            block.extend(buf)
        }
        if block.len() < best.len() {
            best = block
        }
        if reduced {
            return best;
        }
    }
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
                hits += 1
            }
            seen[k] = x
        }
        if hits < d.len() / 500 {
            return best;
        }
    }
    let binary = freq[..9].iter().sum::<usize>() > d.len() / 100;
    let mut jobs = Vec::new();
    let mut test = |mode, param, buf| jobs.push((mode, param, buf));
    if trial || !binary || step == 1 || rare * 50 < d.len() {
        test(3, step, d.to_vec())
    }
    if binary && step > 1 && rare * 50 >= d.len() {
        if trial {
            test(4, step, columns(d, step, false));
            if let Some(buf) = mixed_columns(d, step) {
                test(13, step, buf)
            } else {
                test(11, step, delta_records(d, step))
            }
        }
        test(5, step, columns(d, step, true));
    } else if !binary && trial {
        let json = d.iter().take(128).any(|&b| b == b'{') && freq[b':' as usize] > 5;
        let mut structured = false;
        if json {
            if let Some(buf) = fields::transpose(d, 0) {
                test(10, 0, buf);
                structured = true;
            }
        }
        for sep in *b",;\t|" {
            if freq[sep as usize] < 5 {
                continue;
            }
            if let Some(buf) = table(d, sep) {
                test(6, sep as usize, buf);
                if !json && !d.contains(&b'"') {
                    structured = true;
                    break;
                }
            }
            if json {
                continue;
            }
            if let Some(buf) = fields::transpose(d, sep) {
                test(10, sep as usize, buf);
                structured = true;
                break;
            }
        }
        let mut digits = d.to_vec();
        let threshold = if structured && !json {
            d.len() / 55
        } else {
            d.len() / 1000
        };
        if fields::numbers::<false>(&mut digits) > threshold {
            test(12, 1, digits);
        } else if !structured || json {
            test(9, 1, d.to_vec())
        }
    }
    let parallel = jobs.len() > 1
        && d.len() >= 16384
        && std::thread::available_parallelism().is_ok_and(|p| p.get() > 1);
    let choose = |jobs: Vec<(u8, usize, Vec<u8>)>| {
        jobs.into_iter()
            .map(|(m, p, b)| candidate(m, p, b))
            .min_by_key(Vec::len)
    };
    let winner = if parallel {
        let right = jobs.split_off(jobs.len().div_ceil(2));
        std::thread::scope(|s| {
            let worker = s.spawn(|| choose(jobs));
            let other = choose(right);
            worker
                .join()
                .unwrap()
                .into_iter()
                .chain(other)
                .min_by_key(Vec::len)
        })
    } else {
        choose(jobs)
    };
    if let Some(w) = winner.filter(|w| w.len() < best.len()) {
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
        3..=6 | 11..=13 => {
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
