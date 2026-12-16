// Alternating literal spans and long back-references within a block.
fn number(out: &mut Vec<u8>, mut v: usize) {
    while v >= 128 {
        out.push(v as u8 | 128);
        v >>= 7
    }
    out.push(v as u8)
}
pub fn encode(d: &[u8]) -> Option<Vec<u8>> {
    encode_min(d, 32)
}

pub fn encode_short(d: &[u8]) -> Option<Vec<u8>> {
    encode_min_sampled(d, 8)
}

fn encode_min_sampled(d: &[u8], min_len: usize) -> Option<Vec<u8>> {
    if d.len() < 8192 {
        return encode_min(d, min_len);
    }
    let mut seen = vec![0usize; 1 << 15];
    let (mut i, mut hits) = (0usize, 0usize);
    while i + 8 <= d.len() {
        let key = u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
        let slot = (key.wrapping_mul(0x9e3779b97f4a7c15) >> 32) as usize & (seen.len() - 1);
        let previous = seen[slot];
        if previous < i && previous + 8 <= d.len() && d[previous..previous + 8] == d[i..i + 8] {
            hits += 1;
            if hits >= d.len() / 4096 {
                return encode_min(d, min_len);
            }
        }
        seen[slot] = i;
        i += 64;
    }
    None
}

fn encode_min(d: &[u8], min_len: usize) -> Option<Vec<u8>> {
    if d.len() < min_len * 4 || d.len() < 8 {
        return None;
    }
    let mut seen = vec![0usize; d.len().next_power_of_two().min(1 << 18)];
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i + min_len <= d.len() {
        let key = u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
        let k = (key.wrapping_mul(0x9e3779b97f4a7c15) >> 32) as usize & (seen.len() - 1);
        let j = seen[k];
        seen[k] = i;
        if i == j || d[j..j + min_len] != d[i..i + min_len] {
            i += 1;
            continue;
        }
        let mut len = min_len;
        while i + len < d.len() && d[j + len] == d[i + len] {
            len += 1
        }
        number(&mut out, i - start);
        out.extend(&d[start..i]);
        number(&mut out, i - j);
        number(&mut out, len - min_len);
        i += len;
        start = i;
    }
    if start == 0 {
        return None;
    }
    if start < d.len() {
        number(&mut out, d.len() - start);
        out.extend(&d[start..])
    }
    (out.len() * 10 < d.len() * 9).then_some(out)
}
fn read(src: &mut &[u8]) -> Option<usize> {
    let mut v = 0;
    for shift in [0, 7, 14] {
        let (&b, rest) = src.split_first()?;
        *src = rest;
        v |= ((b & 127) as usize) << shift;
        if b < 128 {
            return Some(v);
        }
    }
    None
}
pub fn decode(mut src: &[u8], n: usize) -> Option<Vec<u8>> {
    decode_min(&mut src, n, 32)
}

pub fn decode_short(src: &[u8], n: usize) -> Option<Vec<u8>> {
    let mut src = src;
    decode_min(&mut src, n, 8)
}

fn decode_min(src: &mut &[u8], n: usize, min_len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(n);
    while !src.is_empty() {
        let count = read(src)?;
        if count > n - out.len() {
            return None;
        }
        out.extend(src.get(..count)?);
        *src = &src[count..];
        if src.is_empty() {
            break;
        }
        let dist = read(src)?;
        let len = min_len + read(src)?;
        if dist == 0 || dist > out.len() || len > n - out.len() {
            return None;
        }
        for _ in 0..len {
            out.push(out[out.len() - dist])
        }
    }
    (out.len() == n).then_some(out)
}
