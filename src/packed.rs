// Pack groups of bounded integers as digits in base `radix`. Whole-byte
// groups avoid per-value rounding to a whole number of bits.
use crate::model::Range;

pub const MAX_ENTROPY_SPAN: u32 = 255;

// The balanced tree avoids sending a frequency table. Estimate the gain
// before invoking the arithmetic coder, especially for uniform fields.
pub fn entropy_encode(
    span: u32,
    values: impl Iterator<Item = u32> + Clone,
    limit: usize,
) -> Option<Vec<u8>> {
    if !(1..=MAX_ENTROPY_SPAN).contains(&span) || limit <= 4 {
        return None;
    }
    let mut histogram = [0u32; 256];
    let mut count = 0;
    for value in values.clone() {
        *histogram.get_mut(value as usize)? += 1;
        count += 1;
    }
    if count < 128 {
        return None;
    }
    let total_log = f64::from(count).log2();
    let bits: f64 = histogram
        .iter()
        .filter(|&&n| n != 0)
        .map(|&n| f64::from(n) * (total_log - f64::from(n).log2()))
        .sum();
    if bits / 8.0 + 12.0 >= limit as f64 {
        return None;
    }
    let mut coder = Range::new::<false>(&[])?;
    let mut tree = [[0u32; 2]; 256];
    for (index, value) in values.enumerate() {
        if index & 255 == 0 && coder.bytes_written() + 4 >= limit {
            return None;
        }
        entropy_symbol::<false>(&mut coder, &mut tree, span, value)?;
    }
    coder.finish::<false>().filter(|bytes| bytes.len() < limit)
}

pub fn entropy_decode(
    span: u32,
    count: usize,
    data: &[u8],
    mut put: impl FnMut(u32) -> Option<()>,
) -> Option<()> {
    if !(1..=MAX_ENTROPY_SPAN).contains(&span) {
        return None;
    }
    let mut coder = Range::new::<true>(data)?;
    let mut tree = [[0u32; 2]; 256];
    for _ in 0..count {
        put(entropy_symbol::<true>(&mut coder, &mut tree, span, 0)?)?;
    }
    coder.finish::<true>()?;
    Some(())
}

fn entropy_symbol<const READ: bool>(
    coder: &mut Range,
    tree: &mut [[u32; 2]; 256],
    span: u32,
    value: u32,
) -> Option<u32> {
    let (mut low, mut high) = (0, span + 1);
    while high - low > 1 {
        let mid = (low + high) / 2;
        let counts = &mut tree[mid as usize];
        let [left, right] = *counts;
        let p = (((right * 2 + 1) << 15) / (left + right + 1)).clamp(1, 65535);
        let bit = coder.bit::<READ>(p, usize::from(value >= mid))?;
        if left + right >= 32768 {
            counts[0] >>= 1;
            counts[1] >>= 1;
        }
        counts[bit] += 1;
        if bit == 1 {
            low = mid;
        } else {
            high = mid;
        }
    }
    Some(low)
}

pub struct Packed {
    radix: u64,
    group: usize,
    bytes: usize,
    tail_bytes: usize,
    count: usize,
}

impl Packed {
    pub fn new(span: u32, count: usize) -> Self {
        let radix = u64::from(span) + 1;
        let mut best = Self {
            radix,
            group: 1,
            bytes: 0,
            tail_bytes: 0,
            count,
        };
        if span == 0 || count == 0 {
            return best;
        }
        let width = |space: u64| ((u64::BITS - (space - 1).leading_zeros()) as usize).div_ceil(8);
        let mut space = 1u64;
        let mut best_len = usize::MAX;
        for group in 1..=count.min(63) {
            let Some(next) = space.checked_mul(radix) else {
                break;
            };
            space = next;
            let bytes = width(space);
            let tail_bytes = width(radix.pow((count % group) as u32));
            let len = count / group * bytes + tail_bytes;
            if len <= best_len {
                best = Self {
                    radix,
                    group,
                    bytes,
                    tail_bytes,
                    count,
                };
                best_len = len;
            }
        }
        best
    }

    pub fn len(&self) -> usize {
        self.count / self.group * self.bytes + self.tail_bytes
    }

    pub fn write(&self, out: &mut Vec<u8>, mut values: impl Iterator<Item = u32>) {
        if self.bytes == 0 {
            return;
        }
        for start in (0..self.count).step_by(self.group) {
            let len = self.group.min(self.count - start);
            let bytes = if len == self.group {
                self.bytes
            } else {
                self.tail_bytes
            };
            let mut code = 0;
            for value in values.by_ref().take(len) {
                debug_assert!(u64::from(value) < self.radix);
                code = code * self.radix + u64::from(value);
            }
            out.extend_from_slice(&code.to_le_bytes()[..bytes]);
        }
    }

    pub fn read(&self, src: &mut &[u8], mut put: impl FnMut(u32) -> Option<()>) -> Option<()> {
        let (data, rest) = src.split_at_checked(self.len())?;
        *src = rest;
        let mut pos = 0;
        let mut digits = [0u32; 63];
        for start in (0..self.count).step_by(self.group) {
            let len = self.group.min(self.count - start);
            let bytes = if len == self.group {
                self.bytes
            } else {
                self.tail_bytes
            };
            let mut word = [0; 8];
            word[..bytes].copy_from_slice(&data[pos..pos + bytes]);
            pos += bytes;
            let mut code = u64::from_le_bytes(word);
            for digit in digits[..len].iter_mut().rev() {
                *digit = (code % self.radix) as u32;
                code /= self.radix;
            }
            if code != 0 {
                return None;
            }
            for &digit in &digits[..len] {
                put(digit)?;
            }
        }
        Some(())
    }
}
