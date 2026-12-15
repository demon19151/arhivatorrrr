// Lossless template for arrays of objects. Values are borrowed byte slices;
// even quoting, escape sequences, and whitespace are part of the template.
use std::collections::HashMap;

const END: u8 = 0;
const STRINGS: u8 = 1;
const DICT: u8 = 2;
const SERIES: u8 = 3;
const FIXED: u8 = 4;
const DELTAS: u8 = 5;

fn row<'a>(data: &'a [u8], layout: &mut Vec<u8>, values: &mut Vec<&'a [u8]>) -> Option<usize> {
    layout.clear();
    values.clear();
    let (mut i, mut depth, mut literal) = (0, 0usize, 0);
    while let Some(&b) = data.get(i) {
        let start = i;
        i += 1;
        let (left, right) = match b {
            b'{' => {
                depth += 1;
                continue;
            }
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    layout.extend_from_slice(&data[literal..i]);
                    return Some(i);
                }
                continue;
            }
            b'"' => {
                while *data.get(i)? != b'"' {
                    i += if data[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
                if data[i..].iter().find(|c| !c.is_ascii_whitespace()) == Some(&b':') {
                    continue;
                }
                (start + 1, i - 1)
            }
            b'-' | b'0'..=b'9' | b't' | b'f' | b'n' => {
                while data
                    .get(i)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || b".+-".contains(c))
                {
                    i += 1;
                }
                (start, i)
            }
            _ => continue,
        };
        if values.len() >= 512 {
            return None;
        }
        layout.extend_from_slice(&data[literal..left]);
        layout.push(0);
        values.push(&data[left..right]);
        literal = right;
    }
    None
}

fn number(s: &[u8]) -> Option<i64> {
    if !(1..=18).contains(&s.len()) || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    s.iter().try_fold(0i64, |n, &b| {
        n.checked_mul(10)?.checked_add(i64::from(b - b'0'))
    })
}

fn integer(s: &[u8]) -> Option<i64> {
    let (negative, digits) = if s.first() == Some(&b'-') {
        (true, s.get(1..)?)
    } else {
        (false, s)
    };
    if digits.is_empty()
        || digits.len() > 18
        || !digits.iter().all(u8::is_ascii_digit)
        || (digits.len() > 1 && digits[0] == b'0')
    {
        return None;
    }
    let magnitude = digits.iter().try_fold(0i64, |n, &b| {
        n.checked_mul(10)?.checked_add(i64::from(b - b'0'))
    })?;
    if negative && magnitude == 0 {
        return None;
    }
    if negative {
        magnitude.checked_neg()
    } else {
        Some(magnitude)
    }
}

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn deltas(values: &[&[u8]]) -> Option<Vec<u8>> {
    let mut numbers = values.iter().map(|&s| integer(s));
    let mut previous = numbers.next()??;
    let mut out = Vec::with_capacity(values.len() * 2 + 9);
    out.push(DELTAS);
    out.extend(previous.to_le_bytes());
    for value in numbers {
        let value = value?;
        let delta = value.checked_sub(previous)?;
        let zigzag = ((delta as u64) << 1) ^ ((delta >> 63) as u64);
        varint(&mut out, zigzag);
        previous = value;
    }
    Some(out)
}

// A minimum width reproduces both fixed-width IDs and natural digit growth.
fn progression(values: &[&[u8]]) -> Option<(usize, i64, i64)> {
    let first = number(values[0])?;
    let step = number(values[1])? - first;
    let width = values.iter().map(|s| s.len()).min()?;
    let mut expected = first;
    for &s in values {
        if number(s)? != expected || (s.len() > width && s[0] == b'0') {
            return None;
        }
        expected = expected.checked_add(step)?;
    }
    Some((width, first, step))
}

fn terminated(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(value);
    out.push(0);
}

// Literal fragments surround each column. Strip common affixes without
// splitting a decimal run, so e.g. user009@example.org ... user100@... works.
fn column(out: &mut Vec<u8>, values: &mut [&[u8]]) {
    let first = values[0];
    let mut left = first.len();
    for value in &values[1..] {
        left = first[..left]
            .iter()
            .zip(*value)
            .take_while(|(a, b)| a == b)
            .count();
    }
    if values.iter().all(|s| s.len() == left) {
        out.extend_from_slice(first);
        return;
    }
    while left > 0 && first[left - 1].is_ascii_digit() {
        left -= 1;
    }
    let mut right = first.len() - left;
    for value in &values[1..] {
        right = first
            .iter()
            .rev()
            .take(right)
            .zip(value[left..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
    }
    while right > 0 && first[first.len() - right].is_ascii_digit() {
        right -= 1;
    }
    terminated(out, &first[..left]);
    for v in values.iter_mut() {
        *v = &v[left..v.len() - right];
    }
    if let Some((width, first, step)) = progression(values) {
        out.extend([SERIES, width as u8]);
        out.extend(first.to_le_bytes());
        out.extend(step.to_le_bytes());
    } else {
        let mut raw = Vec::new();
        strings(&mut raw, values);
        if let Some(delta) = deltas(values).filter(|delta| delta.len() < raw.len()) {
            out.extend(delta);
        } else {
            out.extend(raw);
        }
    }
    out.extend_from_slice(&first[first.len() - right..]);
}

fn strings(out: &mut Vec<u8>, values: &[&[u8]]) {
    let width = values[0].len();
    let fixed = (1..=255).contains(&width) && values.iter().all(|s| s.len() == width);
    if !fixed || width > 1 {
        let mut ids = HashMap::new();
        let mut dict = Vec::new();
        let mut codes = Vec::with_capacity(values.len());
        for &s in values {
            let next_id = ids.len() as u8;
            let id = ids.entry(s).or_insert_with(|| {
                terminated(&mut dict, s);
                next_id
            });
            codes.push(*id);
            if ids.len() > 255.min(values.len() / 2) {
                break;
            }
        }
        if ids.len() <= 255.min(values.len() / 2)
            && dict.len() + values.len()
                < values.iter().map(|s| s.len() + usize::from(!fixed)).sum()
        {
            out.extend([DICT, ids.len() as u8]);
            out.extend(dict);
            out.extend(codes);
            return;
        }
    }
    if fixed {
        out.extend([FIXED, width as u8]);
        for s in values {
            out.extend_from_slice(s);
        }
    } else {
        out.push(STRINGS);
        for s in values {
            terminated(out, s);
        }
    }
}

pub fn transform(data: &[u8]) -> Option<Vec<u8>> {
    let start = data
        .iter()
        .position(|&b| b == b'[')
        .and_then(|i| {
            let j = i
                + 1
                + data[i + 1..]
                    .iter()
                    .position(|c| !c.is_ascii_whitespace())?;
            (data[j] == b'{').then_some(j)
        })
        .or_else(|| data.iter().position(|&b| b == b'{'))?;
    if data[start..].contains(&0) {
        return None;
    }
    let mut template = Vec::new();
    let mut values = Vec::new();
    let mut end = start + row(&data[start..], &mut template, &mut values)?;
    if values.is_empty() {
        return None;
    }
    let next = end
        + data[end..]
            .iter()
            .position(|b| !b.is_ascii_whitespace() && *b != b',')?;
    let sep = &data[end..next];
    let mut columns: Vec<_> = values.iter().map(|&s| vec![s]).collect();
    let mut layout = Vec::new();
    let mut rows = 1usize;
    while data[end..].starts_with(sep) && data.get(end + sep.len()) == Some(&b'{') {
        let pos = end + sep.len();
        let Some(len) = row(&data[pos..], &mut layout, &mut values) else {
            break;
        };
        if layout != template {
            break;
        }
        for (col, &s) in columns.iter_mut().zip(&values) {
            col.push(s);
        }
        rows += 1;
        end = pos + len;
    }
    if rows < 5 || end - start < data.len() / 2 {
        return None;
    }
    let mut out = Vec::new();
    out.extend((rows as u32).to_le_bytes());
    out.extend((start as u32).to_le_bytes());
    out.extend_from_slice(&data[..start]);
    terminated(&mut out, sep);
    let mut parts = template.split(|&b| b == 0);
    out.extend_from_slice(parts.next()?);
    for (mut values, part) in columns.into_iter().zip(parts) {
        column(&mut out, &mut values);
        out.extend_from_slice(part);
    }
    out.extend([0, END]);
    out.extend_from_slice(&data[end..]);
    (out.len() < data.len()).then_some(out)
}

fn take<'a>(src: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = src.split_at_checked(n)?;
    *src = tail;
    Some(head)
}

fn string<'a>(src: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = src.iter().position(|&b| b == 0)?;
    Some(&take(src, n + 1)?[..n])
}

fn integer_bytes(value: i64, buffer: &mut [u8; 20]) -> &[u8] {
    let mut i = buffer.len();
    let mut magnitude = value.unsigned_abs();
    loop {
        i -= 1;
        buffer[i] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
        if magnitude == 0 {
            break;
        }
    }
    if value < 0 {
        i -= 1;
        buffer[i] = b'-';
    }
    &buffer[i..]
}

fn read_varint(src: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..=63).step_by(7) {
        let byte = take(src, 1)?[0];
        if shift == 63 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7f).checked_shl(shift)?;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

pub fn restore(mut src: &[u8], n: usize) -> Option<Vec<u8>> {
    let rows = u32::from_le_bytes(take(&mut src, 4)?.try_into().ok()?) as usize;
    let start = u32::from_le_bytes(take(&mut src, 4)?.try_into().ok()?) as usize;
    if !(5..=n / 2).contains(&rows) || start > n {
        return None;
    }
    let mut out = take(&mut src, start)?.to_vec();
    let sep = string(&mut src)?;
    let mut budget = (n - start).checked_sub(sep.len().checked_mul(rows - 1)?)?;
    let mut records = vec![Vec::new(); rows];
    let mut append = |record: &mut Vec<u8>, bytes: &[u8]| -> Option<()> {
        budget = budget.checked_sub(bytes.len())?;
        record.extend_from_slice(bytes);
        Some(())
    };
    for _ in 0..=512 {
        let literal = string(&mut src)?;
        let tag = take(&mut src, 1)?[0];
        for r in &mut records {
            append(r, literal)?;
        }
        match tag {
            END => {
                if budget != src.len() {
                    return None;
                }
                for (i, r) in records.into_iter().enumerate() {
                    if i != 0 {
                        out.extend_from_slice(sep);
                    }
                    out.extend(r);
                }
                out.extend_from_slice(src);
                return Some(out);
            }
            STRINGS => {
                for r in &mut records {
                    append(r, string(&mut src)?)?;
                }
            }
            FIXED => {
                let len = take(&mut src, 1)?[0] as usize;
                if len == 0 {
                    return None;
                }
                for r in &mut records {
                    append(r, take(&mut src, len)?)?;
                }
            }
            DICT => {
                let mut dict = Vec::new();
                for _ in 0..take(&mut src, 1)?[0] {
                    dict.push(string(&mut src)?);
                }
                for r in &mut records {
                    append(r, dict.get(take(&mut src, 1)?[0] as usize)?)?;
                }
            }
            SERIES => {
                let width = take(&mut src, 1)?[0] as usize;
                if !(1..=18).contains(&width) {
                    return None;
                }
                let mut num = i64::from_le_bytes(take(&mut src, 8)?.try_into().ok()?);
                let step = i64::from_le_bytes(take(&mut src, 8)?.try_into().ok()?);
                let mut digits = [b'0'; 18];
                for r in &mut records {
                    if !(0..1_000_000_000_000_000_000).contains(&num) {
                        return None;
                    }
                    let mut value = num;
                    let mut pos = digits.len();
                    while value != 0 || pos > digits.len() - width {
                        pos -= 1;
                        digits[pos] = b'0' + (value % 10) as u8;
                        value /= 10;
                    }
                    append(r, &digits[pos..])?;
                    num = num.checked_add(step)?;
                }
            }
            DELTAS => {
                let mut value = i64::from_le_bytes(take(&mut src, 8)?.try_into().ok()?);
                let mut digits = [0u8; 20];
                append(&mut records[0], integer_bytes(value, &mut digits))?;
                for row in records.iter_mut().skip(1) {
                    let zigzag = read_varint(&mut src)?;
                    let delta = ((zigzag >> 1) as i64) ^ -((zigzag & 1) as i64);
                    value = value.checked_add(delta)?;
                    append(row, integer_bytes(value, &mut digits))?;
                }
            }
            _ => return None,
        }
    }
    None
}
