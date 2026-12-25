// Binary arithmetic coding. The decoder repeats exactly the encoder's predictions.
pub(crate) struct Range<'a> {
    lo: u32,
    hi: u32,
    code: u32,
    input: &'a [u8],
    output: Vec<u8>,
}
impl Range<'_> {
    pub(crate) fn bytes_written(&self) -> usize {
        self.output.len()
    }

    pub(crate) fn new<const READ: bool>(input: &[u8]) -> Option<Range<'_>> {
        let mut r = Range {
            lo: 0,
            hi: u32::MAX,
            code: 0,
            input,
            output: vec![],
        };
        if READ {
            r.code = u32::from_be_bytes(input.get(..4)?.try_into().ok()?);
            r.input = &input[4..];
        }
        Some(r)
    }

    pub(crate) fn finish<const READ: bool>(mut self) -> Option<Vec<u8>> {
        if READ {
            if !self.input.is_empty() || self.code != self.lo {
                return None;
            }
        } else {
            self.output.extend(self.lo.to_be_bytes());
        }
        Some(self.output)
    }

    #[inline(always)]
    pub(crate) fn bit<const READ: bool>(&mut self, p: u32, actual: usize) -> Option<usize> {
        let mid = self.lo + (((self.hi - self.lo) as u64 * p as u64) >> 16) as u32;
        let bit = if READ {
            (self.code <= mid) as usize
        } else {
            actual
        };
        if bit == 1 {
            self.hi = mid
        } else {
            self.lo = mid + 1
        }
        while self.lo >> 24 == self.hi >> 24 {
            if READ {
                self.code = self.code << 8 | *self.input.first()? as u32;
                self.input = &self.input[1..]
            } else {
                self.output.push((self.lo >> 24) as u8)
            }
            self.lo <<= 8;
            self.hi = self.hi << 8 | 255;
        }
        Some(bit)
    }
}

// Arithmetic-code the positions of a known number of exceptions.
pub fn occupancy<const READ: bool>(mask: &mut [u8], input: &[u8], count: usize) -> Option<Vec<u8>> {
    let mut r = Range::new::<READ>(input)?;
    let mut remaining = mask.len();
    let mut ones = count;
    let mut total = 0;
    for value in mask {
        if remaining == 0 || ones > remaining {
            return None;
        }
        let bit = if ones == 0 || ones == remaining {
            usize::from(ones != 0)
        } else {
            let p = (((ones as u64) << 16) + remaining as u64 / 2) / remaining as u64;
            r.bit::<READ>(p.clamp(1, 65535) as u32, *value as usize)?
        };
        *value = bit as u8;
        total += bit;
        remaining -= 1;
        ones -= bit;
    }
    if total != count || ones != 0 {
        return None;
    }
    r.finish::<READ>()
}

// Two 8-bit counts per node. Discount old evidence when a run breaks.
struct Tables {
    next: Vec<[u16; 2]>,
    stretch: Vec<i32>,
    squash: Vec<u32>,
}
fn tables() -> &'static Tables {
    static T: std::sync::OnceLock<Tables> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = Tables {
            next: vec![],
            stretch: vec![],
            squash: vec![],
        };
        for s in 0..65536u32 {
            let (a, b) = (s & 255, s >> 8);
            let decay = |x: u32| if x > 5 { 4 + x / 3 } else { x };
            t.next.push([
                ((a + 1).min(255) + 256 * decay(b)) as u16,
                (decay(a) + 256 * (b + 1).min(255)) as u16,
            ]);
            t.stretch
                .push((128. * ((b as f64 + 0.25) / (a as f64 + 0.25)).ln()).round() as i32);
        }
        for i in -1536..=1536 {
            t.squash.push(
                (65536. / (1. + (-i as f64 / 128.).exp()))
                    .round()
                    .clamp(1., 65535.) as u32,
            )
        }
        t
    })
}
fn class(c: u8) -> usize {
    match c {
        b'a'..=b'z' => 1,
        b'A'..=b'Z' => 2,
        b'0'..=b'9' => 3,
        0 => 4,
        128..=191 => 5,
        192..=255 => 6,
        b' ' | b'\t' => 7,
        b'\n' | b'\r' => 8,
        _ => 9,
    }
}
fn hash(x: u64) -> usize {
    (x ^ (x >> 31)).wrapping_mul(0x9e3779b97f4a7c15) as usize
}

pub fn run<const READ: bool>(data: &mut [u8], input: &[u8], stride: usize) -> Option<Vec<u8>> {
    predict::<READ, 10, _>(&mut MutableData(data), input, stride, usize::MAX)
}

pub fn text<const READ: bool>(data: &mut [u8], input: &[u8]) -> Option<Vec<u8>> {
    predict::<READ, 14, _>(&mut MutableData(data), input, 1, usize::MAX)
}

pub fn text_compact<const READ: bool>(data: &mut [u8], input: &[u8]) -> Option<Vec<u8>> {
    predict::<READ, 12, _>(&mut MutableData(data), input, 1, usize::MAX)
}

pub fn run_encode(data: &[u8], stride: usize, limit: usize) -> Option<Vec<u8>> {
    predict::<false, 10, _>(&mut SourceData(data), &[], stride, limit)
}

pub fn text_encode(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    predict::<false, 14, _>(&mut SourceData(data), &[], 1, limit)
}

pub fn text_compact_encode(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    predict::<false, 12, _>(&mut SourceData(data), &[], 1, limit)
}

trait PredictionData {
    fn len(&self) -> usize;
    fn get(&self, index: usize) -> u8;
    fn set(&mut self, index: usize, value: u8);
}

struct MutableData<'a>(&'a mut [u8]);
impl PredictionData for MutableData<'_> {
    #[inline(always)]
    fn len(&self) -> usize {
        self.0.len()
    }

    #[inline(always)]
    fn get(&self, index: usize) -> u8 {
        self.0[index]
    }

    #[inline(always)]
    fn set(&mut self, index: usize, value: u8) {
        self.0[index] = value;
    }
}

struct SourceData<'a>(&'a [u8]);
impl PredictionData for SourceData<'_> {
    #[inline(always)]
    fn len(&self) -> usize {
        self.0.len()
    }

    #[inline(always)]
    fn get(&self, index: usize) -> u8 {
        self.0[index]
    }

    #[inline(always)]
    fn set(&mut self, _index: usize, _value: u8) {}
}

fn predict<const READ: bool, const N: usize, D: PredictionData>(
    data: &mut D,
    input: &[u8],
    stride: usize,
    limit: usize,
) -> Option<Vec<u8>> {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        // SAFETY: the runtime check covers the only extra CPU feature used.
        return unsafe { predict_avx2::<READ, N, D>(data, input, stride, limit) };
    }
    predict_inner::<READ, N, D>(data, input, stride, limit)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn predict_avx2<const READ: bool, const N: usize, D: PredictionData>(
    data: &mut D,
    input: &[u8],
    stride: usize,
    limit: usize,
) -> Option<Vec<u8>> {
    predict_inner::<READ, N, D>(data, input, stride, limit)
}

#[inline(always)]
fn predict_inner<const READ: bool, const N: usize, D: PredictionData>(
    data: &mut D,
    input: &[u8],
    stride: usize,
    limit: usize,
) -> Option<Vec<u8>> {
    if !READ && limit <= 4 {
        return None;
    }
    let rich = N == 14;
    let mut r = Range::new::<READ>(input)?;
    let t = tables();
    let size = data.len().next_power_of_two().clamp(4096, 1 << 17);
    let mut nodes = vec![[0u16; 16]; size * 2 * (N - 1)];
    let mut older_word = 0u64;
    // Blocks are bounded to 1 MiB plus transform metadata.
    let mut matches = vec![0u32; size * 8];
    // Disjoint banks and zero padding let LLVM vectorize the mixer. Each
    // prediction still uses the same four weights per input as older archives.
    let [mut by_last, mut by_prefix, mut by_class, mut by_match] = [[[70i32; 16]; 256]; 4];
    let (mut history, mut types, mut word, mut prev_word) = (0u64, 0u64, 0u64, 0u64);
    let (mut pos, mut length) = (0usize, 0usize);
    for i in 0..data.len() {
        // Bytes already emitted and the final four bytes cannot be reclaimed.
        if !READ && i % 128 == 0 && r.output.len() + 4 >= limit {
            return None;
        }
        let last = (history & 255) as usize;
        let key = (hash(history & 0xffffffffff) >> 16) & (matches.len() - 1);
        if length == 0 {
            pos = matches[key] as usize;
            if pos > 0 {
                length = 1
            }
        }
        matches[key] = i as u32;
        let predicted = data.get(pos) as usize;
        let above = if i >= stride {
            data.get(i - stride) as u64
        } else {
            0
        };
        let ctx = [
            0,
            history & 255,
            history & 65535,
            history & 0xffffff,
            history & 0xffffffffff,
            history,
            types & 0xffffff,
            word,
            if stride > 1 {
                above * 256 + last as u64
            } else {
                prev_word.wrapping_mul(31337) ^ word
            },
            history & 0xffffffff,
            (types & 0xfffff) * 256 + last as u64,
            (types & 0xfff) ^ (history & 0xffff00),
            older_word.wrapping_mul(101) ^ prev_word.wrapping_mul(997) ^ word,
        ];
        let pair = (((types & 15) << 4) | ((types >> 4) & 15)) as usize;
        // Before the first two bytes, the absent history is byte zero (class 4).
        let pair = if i < 2 {
            class(last as u8) * 16 + class(0)
        } else {
            pair
        };
        let actual = data.get(i) as usize;
        let mut prefix = 1usize;
        let mut index = [0; N];
        let mut matched = length > 0;
        for shift in (0..8).rev() {
            if shift == 7 || shift == 3 {
                for j in 0..N - 1 {
                    let h = hash(ctx[j].wrapping_mul(257).wrapping_add(prefix as u64));
                    index[j] = j * size * 2 + ((h >> 24) & (size * 2 - 1));
                    if rich && j >= 2 {
                        // The unused root slot identifies colliding context histories.
                        let row = &mut nodes[index[j]];
                        let tag = (h >> 8) as u16;
                        if row[0] != tag {
                            *row = [0; 16];
                            row[0] = tag
                        }
                    }
                }
            }
            let depth = 1 << (3 - shift % 4);
            let node = (prefix & (depth - 1)) | depth;
            let mut x = [0; 16];
            for j in 0..N - 1 {
                x[j] = t.stretch[nodes[index[j]][node] as usize]
            }
            if matched {
                x[N - 1] = (340 + length.ilog2().min(10) as i32 * 80)
                    * if predicted >> shift & 1 == 1 { 1 } else { -1 }
            }
            let group = shift * 16
                + if matched {
                    1 + length.ilog2().min(14) as usize
                } else {
                    0
                };
            let a = &mut by_last[last];
            let b = &mut by_prefix[prefix];
            let c = &mut by_class[pair];
            let d = &mut by_match[group];
            let dot: i32 = (0..16).map(|j| (a[j] + b[j] + c[j] + d[j]) * x[j]).sum();
            let p = t.squash[((dot >> 12) + 1536).clamp(0, 3072) as usize];
            let bit = r.bit::<READ>(p, (actual >> shift) & 1)?;
            let err = (bit as i32 * 65536 - p as i32) >> if rich { 6 } else { 4 };
            for j in 0..16 {
                let delta = (err * x[j] + 32768) >> 16;
                a[j] = (a[j] + delta).clamp(-16384, 16384);
                b[j] = (b[j] + delta).clamp(-16384, 16384);
                c[j] = (c[j] + delta).clamp(-16384, 16384);
                d[j] = (d[j] + delta).clamp(-16384, 16384);
            }
            for &idx in &index[..N - 1] {
                let state = &mut nodes[idx][node];
                *state = t.next[*state as usize][bit];
            }
            prefix = prefix * 2 + bit;
            matched &= predicted >> shift & 1 == bit;
        }
        let c = prefix as u8;
        data.set(i, c);
        if matched {
            length += 1;
            pos += 1
        } else {
            length = 0
        }
        history = history << 8 | c as u64;
        types = types << 4 | class(c) as u64;
        if c.is_ascii_alphanumeric() || c >= 128 {
            word = word
                .wrapping_mul(263)
                .wrapping_add(c.to_ascii_lowercase() as u64)
        } else if word != 0 {
            older_word = prev_word;
            prev_word = word;
            word = 0
        }
    }
    r.finish::<READ>()
        .filter(|bytes| READ || bytes.len() < limit)
}

#[cfg(test)]
mod tests {
    use super::occupancy;

    #[test]
    fn dispatched_mixer_matches_portable_stream() {
        let bytes = b"Abracadabra, test, 1463.\r\n\x00\xff".repeat(120);
        let mut src = super::SourceData(&bytes);
        let reference = super::predict_inner::<false, 12, _>(&mut src, &[], 1, usize::MAX).unwrap();
        let coded = super::text_compact_encode(&bytes, usize::MAX).unwrap();
        assert_eq!(coded, reference);
        let mut decoded = vec![0; bytes.len()];
        super::text_compact::<true>(&mut decoded, &reference).unwrap();
        assert!(decoded == bytes);
    }

    #[test]
    fn occupancy_roundtrips_sparse_masks_and_edge_runs() {
        let len = 16_384;
        let mut masks = Vec::new();
        let mut head = vec![0; len];
        head[..73].fill(1);
        head[4_000..4_032].fill(1);
        masks.push(head);
        let mut tail = vec![0; len];
        tail[200..280].fill(1);
        tail[len - 91..].fill(1);
        masks.push(tail);
        let mut isolated = vec![0; len];
        for i in (0..len).step_by(71) {
            isolated[i] = 1;
        }
        masks.push(isolated);
        let mut one_head = vec![0; len];
        one_head[..96].fill(1);
        masks.push(one_head);
        let mut one_tail = vec![0; len];
        one_tail[len - 96..].fill(1);
        masks.push(one_tail);
        let mut one_middle = vec![0; len];
        one_middle[8_000..8_096].fill(1);
        masks.push(one_middle);

        for original in masks {
            let count = original.iter().map(|&b| b as usize).sum::<usize>();
            let mut encoded_input = original.clone();
            let encoded = occupancy::<false>(&mut encoded_input, &[], count).unwrap();
            let mut decoded = vec![0; len];
            occupancy::<true>(&mut decoded, &encoded, count).unwrap();
            assert_eq!(decoded, original);
        }
    }
}
