// Fixed-width little-endian records, grouped into 32-bit columns. Use the
// minimum and a packed offset, or store an exact arithmetic progression.
fn words(data: &[u8], width: usize, col: usize) -> impl Iterator<Item = u32> + '_ {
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
        for value in values {
            min = min.min(value);
            max = max.max(value);
            expected = expected.wrapping_add(step);
            series &= value == expected;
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
        } else if bits == 32 {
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
        if out.len() >= limit {
            return None;
        }
    }
    Some(out)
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
        let cells = out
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
