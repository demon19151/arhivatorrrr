// Fixed-width little-endian records, grouped into 32-bit columns. Use the
// minimum and a packed offset, or store an exact arithmetic progression.
use crate::packed::{self, Packed};

const RADIX: u8 = 35;
const DELTA: u8 = 36;
const ENTROPY: u8 = 37;
const EXCEPTIONS: u8 = 38;
const DELTA_ENTROPY: u8 = 39;

fn deltas(
    data: &[u8],
    width: usize,
    col: usize,
    first: u32,
) -> impl Iterator<Item = i32> + Clone + '_ {
    words(data, width, col).skip(1).scan(first, |prev, value| {
        let residual = value.wrapping_sub(*prev) as i32;
        *prev = value;
        Some(residual)
    })
}

fn words(data: &[u8], width: usize, col: usize) -> impl Iterator<Item = u32> + Clone + '_ {
    data.chunks_exact(width)
        .map(move |row| u32::from_le_bytes(row[col..col + 4].try_into().unwrap()))
}

pub fn encode(data: &[u8], width: usize, limit: usize) -> Option<Vec<u8>> {
    if !(4..=64).contains(&width) || !width.is_multiple_of(4) || !data.len().is_multiple_of(width) {
        return None;
    }
    let rows = data.len() / width;
    if rows < 8 {
        return None;
    }
    let mut out = Vec::new();
    for col in (0..width).step_by(4) {
        let mut values = words(data, width, col);
        let first = values.next()?;
        let second = values.next()?;
        let step = second.wrapping_sub(first);
        let (mut min, mut max) = (first.min(second), first.max(second));
        let mut expected = second;
        let mut series = true;
        let mut prev = second;
        let (mut min_delta, mut max_delta) = (step as i32, step as i32);
        for value in values {
            min = min.min(value);
            max = max.max(value);
            expected = expected.wrapping_add(step);
            series &= value == expected;
            let delta = value.wrapping_sub(prev) as i32;
            min_delta = min_delta.min(delta);
            max_delta = max_delta.max(delta);
            prev = value;
        }
        let bits = u32::BITS - (max - min).leading_zeros();
        let bytes = (rows * bits as usize).div_ceil(8);
        if series && bytes > 4 {
            out.push(33);
            out.extend(first.to_le_bytes());
            out.extend(step.to_le_bytes());
        } else if step == 1
            && bytes > 8
            && min == 0
            && max < u32::MAX
            && words(data, width, col)
                .enumerate()
                .all(|(i, x)| (u64::from(first) + i as u64) % (u64::from(max) + 1) == u64::from(x))
        {
            out.push(34);
            out.extend(first.to_le_bytes());
            out.extend((max + 1).to_le_bytes());
        } else {
            let original = if bits == 32 { bytes } else { bytes + 4 };
            let radix = Packed::new(max - min, rows);
            let span = (i64::from(max_delta) - i64::from(min_delta)) as u32;
            let delta = Packed::new(span, rows - 1);
            let budget = original.min(radix.len() + 8).min(delta.len() + 12);
            let entropy = packed::entropy_encode(
                max - min,
                words(data, width, col).map(|value| value - min),
                budget.saturating_sub(9),
            );
            let delta_budget = entropy.as_ref().map_or(budget, |bytes| bytes.len() + 9);
            let delta_entropy = packed::entropy_encode(
                span,
                deltas(data, width, col, first)
                    .map(|value| (i64::from(value) - i64::from(min_delta)) as u32),
                delta_budget.saturating_sub(13),
            );
            if let Some(coded) = delta_entropy {
                out.push(DELTA_ENTROPY);
                out.extend(first.to_le_bytes());
                out.extend(min_delta.to_le_bytes());
                out.push(span as u8);
                out.extend((coded.len() as u32).to_le_bytes());
                out.extend(coded);
            } else if let Some(coded) = entropy {
                out.push(ENTROPY);
                out.extend(min.to_le_bytes());
                out.push((max - min) as u8);
                out.extend((coded.len() as u32).to_le_bytes());
                out.extend(coded);
            } else if let Some(coded) = (max - min > packed::MAX_ENTROPY_SPAN && rows >= 256)
                .then(|| exceptions(data, width, col, max - min, budget))
                .flatten()
            {
                out.extend(coded);
            } else if delta.len() + 12 < original.min(radix.len() + 8) {
                out.push(DELTA);
                out.extend(first.to_le_bytes());
                out.extend(span.to_le_bytes());
                out.extend(min_delta.to_le_bytes());
                delta.write(
                    &mut out,
                    deltas(data, width, col, first)
                        .map(|value| (i64::from(value) - i64::from(min_delta)) as u32),
                );
            } else if radix.len() + 8 < original {
                out.push(RADIX);
                out.extend(min.to_le_bytes());
                out.extend((max - min).to_le_bytes());
                radix.write(&mut out, words(data, width, col).map(|x| x - min));
            } else {
                packed_bits(&mut out, data, width, col, bits, min);
            }
        }
        if out.len() >= limit {
            return None;
        }
    }
    Some(out)
}

// A few unusually large or sentinel values need not widen the entire column.
// Estimate one dense interval from a sample, then account for every exception.
fn exceptions(
    data: &[u8],
    width: usize,
    col: usize,
    full_span: u32,
    budget: usize,
) -> Option<Vec<u8>> {
    const SAMPLES: usize = 64;
    const CORE: usize = 60;
    let rows = data.len() / width;
    let mut sample: [u32; SAMPLES] = std::array::from_fn(|index| {
        let offset = (index * rows / SAMPLES) * width + col;
        u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
    });
    sample.sort_unstable();
    let core = sample
        .windows(CORE)
        .min_by_key(|run| run[CORE - 1] - run[0])?;
    let sample_span = core[CORE - 1] - core[0];
    if sample_span >= (full_span / 4).min(u32::from(u16::MAX)) {
        return None;
    }
    // Sample extrema need a margin so ordinary values just outside the
    // sample do not become literals. Measure the exact extrema below.
    let margin = (sample_span / 8).max(1);
    let lower = core[0].saturating_sub(margin);
    let upper = core[CORE - 1].saturating_add(margin);
    let mut min = u32::MAX;
    let mut max = 0;
    let mut outliers = Vec::new();
    let capacity = budget.checked_sub(7)?;
    for value in words(data, width, col) {
        if value < lower || value > upper {
            if outliers.len() + 4 > capacity {
                return None;
            }
            outliers.extend(value.to_le_bytes());
        } else {
            min = min.min(value);
            max = max.max(value);
        }
    }
    let span = u16::try_from(max.checked_sub(min)?).ok()?;
    let packing = Packed::new(u32::from(span) + 1, rows);
    if packing.len() + outliers.len() > capacity {
        return None;
    }
    let mut out = vec![EXCEPTIONS];
    out.extend(min.to_le_bytes());
    out.extend(span.to_le_bytes());
    packing.write(
        &mut out,
        words(data, width, col).map(|value| value.wrapping_sub(min).min(u32::from(span) + 1)),
    );
    out.extend(outliers);
    Some(out)
}

fn packed_bits(out: &mut Vec<u8>, data: &[u8], width: usize, col: usize, bits: u32, min: u32) {
    if bits == 32 {
        out.push(32);
        for value in words(data, width, col) {
            out.extend(value.to_le_bytes());
        }
    } else {
        out.push(bits as u8);
        out.extend(min.to_le_bytes());
        if bits != 0 {
            let (mut buf, mut filled) = (0u64, 0u32);
            for value in words(data, width, col) {
                buf |= u64::from(value - min) << filled;
                filled += bits;
                while filled >= 8 {
                    out.push(buf as u8);
                    buf >>= 8;
                    filled -= 8;
                }
            }
            if filled != 0 {
                out.push(buf as u8);
            }
        }
    }
}

pub fn decode(mut src: &[u8], n: usize, width: usize) -> Option<Vec<u8>> {
    if !(4..=64).contains(&width)
        || !width.is_multiple_of(4)
        || !n.is_multiple_of(width)
        || n / width < 8
    {
        return None;
    }
    let rows = n / width;
    let mut out = vec![0; n];
    for col in (0..width).step_by(4) {
        let (&bits, rest) = src.split_first()?;
        src = rest;
        let mut cells = out
            .chunks_exact_mut(width)
            .map(|row| &mut row[col..col + 4]);
        if bits == 32 {
            let (values, rest) = src.split_at_checked(rows * 4)?;
            src = rest;
            for (cell, value) in cells.zip(values.as_chunks::<4>().0) {
                cell.copy_from_slice(value);
            }
            continue;
        }
        let (base, rest) = src.split_at_checked(4)?;
        let mut base = u32::from_le_bytes(base.try_into().ok()?);
        src = rest;
        if bits == DELTA_ENTROPY {
            let (minimum, rest) = src.split_at_checked(4)?;
            let minimum = i32::from_le_bytes(minimum.try_into().ok()?);
            let (&span, rest) = rest.split_first()?;
            let (len, rest) = rest.split_at_checked(4)?;
            let len = u32::from_le_bytes(len.try_into().ok()?) as usize;
            let (coded, rest) = rest.split_at_checked(len)?;
            src = rest;
            cells.next()?.copy_from_slice(&base.to_le_bytes());
            packed::entropy_decode(u32::from(span), rows - 1, coded, |digit| {
                let delta = i32::try_from(i64::from(minimum) + i64::from(digit)).ok()?;
                base = base.wrapping_add_signed(delta);
                cells.next()?.copy_from_slice(&base.to_le_bytes());
                Some(())
            })?;
            continue;
        }
        if bits == EXCEPTIONS {
            let (span, rest) = src.split_at_checked(2)?;
            let span = u32::from(u16::from_le_bytes(span.try_into().ok()?));
            base.checked_add(span)?;
            let packing = Packed::new(span + 1, rows);
            let (mut digits, rest) = rest.split_at_checked(packing.len())?;
            src = rest;
            packing.read(&mut digits, |digit| {
                let cell = cells.next()?;
                if digit == span + 1 {
                    let (literal, rest) = src.split_at_checked(4)?;
                    cell.copy_from_slice(literal);
                    src = rest;
                } else {
                    cell.copy_from_slice(&(base + digit).to_le_bytes());
                }
                Some(())
            })?;
            continue;
        }
        if bits == ENTROPY {
            let (&span, rest) = src.split_first()?;
            let (len, rest) = rest.split_at_checked(4)?;
            let len = u32::from_le_bytes(len.try_into().ok()?) as usize;
            let (coded, rest) = rest.split_at_checked(len)?;
            src = rest;
            packed::entropy_decode(u32::from(span), rows, coded, |digit| {
                cells
                    .next()?
                    .copy_from_slice(&base.checked_add(digit)?.to_le_bytes());
                Some(())
            })?;
            continue;
        }
        if bits == RADIX || bits == DELTA {
            let (span, rest) = src.split_at_checked(4)?;
            let span = u32::from_le_bytes(span.try_into().ok()?);
            src = rest;
            let delta_min = if bits == DELTA {
                let (min, rest) = src.split_at_checked(4)?;
                src = rest;
                cells.next()?.copy_from_slice(&base.to_le_bytes());
                i32::from_le_bytes(min.try_into().ok()?)
            } else {
                0
            };
            let count = rows - usize::from(bits == DELTA);
            Packed::new(span, count).read(&mut src, |digit| {
                let value = if bits == DELTA {
                    let delta = i32::try_from(i64::from(delta_min) + i64::from(digit)).ok()?;
                    base = base.wrapping_add_signed(delta);
                    base
                } else {
                    base.checked_add(digit)?
                };
                cells.next()?.copy_from_slice(&value.to_le_bytes());
                Some(())
            })?;
            continue;
        }
        if bits == 33 || bits == 34 {
            let (step, rest) = src.split_at_checked(4)?;
            let step = u32::from_le_bytes(step.try_into().ok()?);
            if bits == 34 && base >= step {
                return None;
            }
            src = rest;
            for cell in cells {
                cell.copy_from_slice(&base.to_le_bytes());
                if bits == 33 {
                    base = base.wrapping_add(step);
                } else {
                    base += 1;
                    if base == step {
                        base = 0;
                    }
                }
            }
            continue;
        }
        if bits > 31 {
            return None;
        }
        let (values, rest) = src.split_at_checked((rows * bits as usize).div_ceil(8))?;
        src = rest;
        let mut values = values.iter();
        let mask = (1u64 << bits) - 1;
        let (mut buf, mut filled) = (0u64, 0u8);
        for cell in cells {
            while filled < bits {
                buf |= u64::from(*values.next()?) << filled;
                filled += 8;
            }
            let value = base.checked_add((buf & mask) as u32)?;
            cell.copy_from_slice(&value.to_le_bytes());
            buf >>= bits;
            filled -= bits;
        }
        if buf != 0 {
            return None;
        }
    }
    src.is_empty().then_some(out)
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};

    #[test]
    fn skewed_delta_stream_wraps_and_rejects_truncation() {
        let mut value = u32::MAX - 50;
        let data: Vec<u8> = (0..2051)
            .flat_map(|i| {
                value = value.wrapping_add(if i % 19 == 0 { 8 } else { 1 });
                value.to_le_bytes()
            })
            .collect();
        let coded = encode(&data, 4, data.len()).unwrap();
        assert_eq!(coded[0], super::DELTA_ENTROPY);
        assert_eq!(
            decode(&coded, data.len(), 4).as_deref(),
            Some(data.as_slice())
        );
        assert!(decode(&coded[..coded.len() - 1], data.len(), 4).is_none());
    }

    #[test]
    fn outliers_restore_across_column_boundaries() {
        let mut data = Vec::new();
        for row in 0..1021u32 {
            let value = if row % 113 == 0 {
                u32::MAX - row
            } else {
                40_000 + row * 53 % 1000
            };
            data.extend(value.to_le_bytes());
            data.extend((row * 4 + 7).to_le_bytes());
        }
        let coded = encode(&data, 8, data.len()).unwrap();
        assert_eq!(coded[0], super::EXCEPTIONS);
        assert_eq!(
            decode(&coded, data.len(), 8).as_deref(),
            Some(data.as_slice())
        );
        assert!(decode(&coded[..coded.len() - 1], data.len(), 8).is_none());
    }

    #[test]
    fn skewed_columns_use_entropy_coding() {
        let data: Vec<u8> = (0..2051u32)
            .flat_map(|i| {
                let value = if i % 19 == 0 { i * 37 % 129 } else { i % 3 };
                (value + 7).to_le_bytes()
            })
            .collect();
        let packed = encode(&data, 4, data.len()).unwrap();
        assert!(matches!(packed[0], super::ENTROPY | super::DELTA_ENTROPY));
        assert_eq!(
            decode(&packed, data.len(), 4).as_deref(),
            Some(data.as_slice())
        );
        assert!(decode(&packed[..packed.len() - 1], data.len(), 4).is_none());
    }

    #[test]
    fn packs_non_power_of_two_ranges_and_wrapping_deltas() {
        let data: Vec<u8> = (0..257u32)
            .flat_map(|i| (i * 2 % 9).to_le_bytes())
            .collect();
        let packed = encode(&data, 4, data.len()).unwrap();
        assert!(matches!(packed[0], super::RADIX | super::DELTA_ENTROPY));
        assert_eq!(decode(&packed, data.len(), 4), Some(data));

        let mut value = u32::MAX - 8;
        let data: Vec<u8> = (0..257i32)
            .flat_map(|i| {
                value = value.wrapping_add_signed(i % 9 - 3);
                value.to_le_bytes()
            })
            .collect();
        let packed = encode(&data, 4, data.len()).unwrap();
        assert!(matches!(packed[0], super::DELTA | super::DELTA_ENTROPY));
        assert_eq!(decode(&packed, data.len(), 4), Some(data));
    }

    #[test]
    fn packed_columns_restore_all_modes_and_odd_bit_counts() {
        let mut data = Vec::new();
        for i in 0..67u32 {
            for x in [
                i.wrapping_mul(300_000_000),
                12 + i % 17,
                0x1234_5678,
                (i % 2) * u32::MAX,
            ] {
                data.extend(x.to_le_bytes());
            }
        }
        let packed = encode(&data, 16, data.len()).unwrap();
        assert!(decode(&packed, data.len(), 16).is_some_and(|out| out == data));
        assert!(decode(&packed[..packed.len() - 1], data.len(), 16).is_none());
    }
}
