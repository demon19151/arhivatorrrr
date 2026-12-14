// Alternating literal spans and long back-references within a block.
fn number(out: &mut Vec<u8>, mut v: usize) {
    while v >= 128 {
        out.push(v as u8 | 128);
        v >>= 7
    }
    out.push(v as u8)
}
pub fn encode(d: &[u8]) -> Option<Vec<u8>> {
    if d.len() < 256 {
        return None;
    }
    let mut seen = vec![0usize; d.len().next_power_of_two().min(1 << 18)];
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i + 32 <= d.len() {
        let key = u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
        let k = (key.wrapping_mul(0x9e3779b97f4a7c15) >> 32) as usize & (seen.len() - 1);
        let j = seen[k];
        seen[k] = i;
        if i == j || d[j..j + 32] != d[i..i + 32] {
            i += 1;
            continue;
        }
        let mut len = 32;
        while i + len < d.len() && d[j + len] == d[i + len] {
            len += 1
        }
        number(&mut out, i - start);
        out.extend(&d[start..i]);
        number(&mut out, i - j);
        number(&mut out, len - 32);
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
    let mut out = Vec::with_capacity(n);
    while !src.is_empty() {
        let count = read(&mut src)?;
        if count > n - out.len() {
            return None;
        }
        out.extend(src.get(..count)?);
        src = &src[count..];
        if src.is_empty() {
            break;
        }
        let dist = read(&mut src)?;
        let len = 32 + read(&mut src)?;
        if dist == 0 || dist > out.len() || len > n - out.len() {
            return None;
        }
        for _ in 0..len {
            out.push(out[out.len() - dist])
        }
    }
    (out.len() == n).then_some(out)
}
