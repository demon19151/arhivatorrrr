// Binary arithmetic coding. The decoder repeats exactly the encoder's predictions.
struct Range<'a> {
    lo: u32,
    hi: u32,
    code: u32,
    input: &'a [u8],
    output: Vec<u8>,
}
impl Range<'_> {
    #[inline(always)]
    fn bit<const READ: bool>(&mut self, p: u32, actual: usize) -> Option<usize> {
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
    predict::<READ, 10>(data, input, stride)
}

pub fn text<const READ: bool>(data: &mut [u8], input: &[u8]) -> Option<Vec<u8>> {
    predict::<READ, 14>(data, input, 1)
}

pub fn text_compact<const READ: bool>(data: &mut [u8], input: &[u8]) -> Option<Vec<u8>> {
    predict::<READ, 12>(data, input, 1)
}

fn predict<const READ: bool, const N: usize>(
    data: &mut [u8],
    input: &[u8],
    stride: usize,
) -> Option<Vec<u8>> {
    let rich = N == 14;
    let mut r = Range {
        lo: 0,
        hi: u32::MAX,
        code: 0,
        input,
        output: vec![],
    };
    if READ {
        r.code = u32::from_be_bytes(input.get(..4)?.try_into().ok()?);
        r.input = &input[4..]
    }
    let t = tables();
    let size = data.len().next_power_of_two().clamp(4096, 1 << 17);
    let mut nodes = vec![[0u16; 16]; size * 2 * (N - 1)];
    let mut older_word = 0u64;
    let mut matches = vec![0usize; size * 8];
    let mut weights = [[70i32; N]; 1024];
    let (mut history, mut types, mut word, mut prev_word) = (0u64, 0u64, 0u64, 0u64);
    let (mut pos, mut length) = (0usize, 0usize);
    for i in 0..data.len() {
        let last = (history & 255) as usize;
        let key = (hash(history & 0xffffffffff) >> 16) & (matches.len() - 1);
        if length == 0 {
            pos = matches[key];
            if pos > 0 {
                length = 1
            }
        }
        matches[key] = i;
        let predicted = data[pos] as usize;
        let above = if i >= stride {
            data[i - stride] as u64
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
            let mut x = [0; N];
            for j in 0..N - 1 {
                x[j] = t.stretch[nodes[index[j]][node] as usize]
            }
            if matched {
                x[N - 1] = (340 + length.ilog2().min(10) as i32 * 80)
                    * if predicted >> shift & 1 == 1 { 1 } else { -1 }
            }
            let groups = [
                last,
                256 + prefix,
                512 + class(last as u8) * 16 + class((history >> 8) as u8),
                768 + shift * 16
                    + if matched {
                        1 + length.ilog2().min(14) as usize
                    } else {
                        0
                    },
            ];
            let mut dot = 0;
            for k in groups {
                for j in 0..N {
                    dot += weights[k][j] * x[j]
                }
            }
            let p = t.squash[((dot >> 12) + 1536).clamp(0, 3072) as usize];
            let bit = r.bit::<READ>(p, (data[i] as usize >> shift) & 1)?;
            let err = (bit as i32 * 65536 - p as i32) >> if rich { 6 } else { 4 };
            for j in 0..N {
                let delta = (err * x[j] + 32768) >> 16;
                for k in groups {
                    weights[k][j] = (weights[k][j] + delta).clamp(-16384, 16384)
                }
                if j < N - 1 {
                    let state = &mut nodes[index[j]][node];
                    *state = t.next[*state as usize][bit]
                }
            }
            prefix = prefix * 2 + bit;
            matched &= predicted >> shift & 1 == bit;
        }
        let c = prefix as u8;
        data[i] = c;
        if matched {
            length += 1;
            pos += 1
        } else {
            length = 0
        }
        history = history << 8 | c as u64;
        types = types << 4 | class(c) as u64;
        if c.is_ascii_alphanumeric() || c >= 128 {
            word = word.wrapping_mul(263) + c.to_ascii_lowercase() as u64
        } else if word != 0 {
            older_word = prev_word;
            prev_word = word;
            word = 0
        }
    }
    if READ {
        if !r.input.is_empty() || r.code != r.lo {
            return None;
        }
    } else {
        r.output.extend(r.lo.to_be_bytes())
    }
    Some(r.output)
}
