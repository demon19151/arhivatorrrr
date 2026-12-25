// Lossless template for arrays of objects. Values are borrowed byte slices;
// even quoting, escape sequences, and whitespace are part of the template.
use std::collections::HashMap;

const END: u8 = 0;
const STRINGS: u8 = 1;
const DICT: u8 = 2;
const SERIES: u8 = 3;
const FIXED: u8 = 4;
const DELTAS: u8 = 5;
const MAX_ROWS: usize = 1 << 16;
const MAX_CELLS: usize = 1 << 20;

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
                    i += if *data.get(i)? == b'\\' { 2 } else { 1 };
                }
                i += 1;
                if data.get(i..)?.iter().find(|c| !c.is_ascii_whitespace()) == Some(&b':') {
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
    let mut previous = integer(values[0])?;
    let mut out = Vec::with_capacity(values.len() * 2 + 9);
    out.push(DELTAS);
    out.extend(previous.to_le_bytes());
    let sign = values[0].first() == Some(&b'-');
    let width = values[0].len();
    for &s in &values[1..] {
        let value = integer(s)?;
        if (value < 0) != sign || s.len() != width {
            return None;
        }
        let delta = value.checked_sub(previous)?;
        let zigzag = ((delta as u64) << 1) ^ ((delta >> 63) as u64);
        varint(&mut out, zigzag);
        previous = value;
    }
    Some(out)
}

// A minimum width reproduces both fixed-width IDs and natural digit growth.
fn progression(values: &[&[u8]], padded: bool) -> Option<(usize, i64, i64)> {
    let first = number(values[0])?;
    let step = number(values[1])?.checked_sub(first)?;
    let width = values.iter().map(|s| s.len()).min()?;
    let allowed_width = if padded { width } else { 1 };
    let mut expected = first;
    for &s in values {
        if number(s)? != expected || (s.len() > allowed_width && s[0] == b'0') {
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
fn column(out: &mut Vec<u8>, values: &mut [&[u8]], padded: bool) {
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
    if values.iter().any(|s| s.len() < left) {
        strings(out, values);
        return;
    }
    while left > 0 && first[left - 1].is_ascii_digit() {
        left -= 1;
    }
    let mut right = first.len() - left;
    for value in &values[1..] {
        if value.len() < left {
            strings(out, values);
            return;
        }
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
    if let Some((width, first, step)) = progression(values, padded) {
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

// The existing template decoder is byte-oriented: it also works on CSV
// columns, including quotes and the original separators as literal bytes.
pub fn table(data: &[u8], sep: u8) -> Option<Vec<u8>> {
    let start = data.iter().position(|&b| b == b'\n')? + 1;
    let end = data.iter().rposition(|&b| b == b'\n')? + 1;
    let body = &data[start..end];
    if body.contains(&0) {
        return None;
    }
    let (ranges, rows, cols) = crate::fields::csv_fields(body, sep)?;
    if !(2..=128).contains(&cols) || !(8..=MAX_ROWS).contains(&rows) || ranges.len() > MAX_CELLS {
        return None;
    }
    let eol = if body.ends_with(b"\r\n") {
        &b"\r\n"[..]
    } else {
        &b"\n"[..]
    };
    let mut out = Vec::new();
    out.extend((rows as u32).to_le_bytes());
    out.extend((start as u32).to_le_bytes());
    out.extend_from_slice(&data[..start]);
    terminated(&mut out, eol);
    let mut values = Vec::with_capacity(rows);
    for col in 0..cols {
        if col != 0 {
            out.push(sep);
        }
        values.clear();
        for &(left, right) in ranges[col..].iter().step_by(cols) {
            values.push(&body[left..right]);
        }
        column(&mut out, &mut values, true);
    }
    out.extend([0, END]);
    out.extend_from_slice(&data[end - eol.len()..]);
    // Mixed line endings or a partial multiline field must fall back intact.
    (out.len() < data.len() && restore(&out, data.len()).as_deref() == Some(data)).then_some(out)
}

pub fn transform(data: &[u8]) -> Option<Vec<u8>> {
    transform_with_padding(data, false)
}

pub fn transform_with_padding(data: &[u8], padded: bool) -> Option<Vec<u8>> {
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
        .or_else(|| {
            let (mut quoted, mut escaped) = (false, false);
            for (i, &b) in data.iter().enumerate() {
                if escaped {
                    escaped = false;
                } else if quoted && b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    quoted = !quoted;
                } else if !quoted && b == b'{' {
                    return Some(i);
                }
            }
            None
        })?;
    if data.get(start..)?.contains(&0) {
        return None;
    }
    let mut template = Vec::new();
    let mut values = Vec::new();
    let mut end = start.checked_add(row(data.get(start..)?, &mut template, &mut values)?)?;
    if values.is_empty() {
        return None;
    }
    let end_slice = data.get(end..)?;
    let next = end.checked_add(
        end_slice
            .iter()
            .position(|b| !b.is_ascii_whitespace() && *b != b',')?,
    )?;
    let sep = data.get(end..next)?;
    let mut columns: Vec<_> = values.iter().map(|&s| vec![s]).collect();
    let mut layout = Vec::new();
    let mut rows = 1usize;
    while data.get(end..)?.starts_with(sep)
        && end.checked_add(sep.len()).and_then(|i| data.get(i)) == Some(&b'{')
    {
        if rows >= MAX_ROWS || rows.checked_add(1)?.checked_mul(columns.len())? > MAX_CELLS {
            break;
        }
        let pos = end.checked_add(sep.len())?;
        let Some(len) = row(data.get(pos..)?, &mut layout, &mut values) else {
            break;
        };
        if layout != template {
            break;
        }
        for (col, &s) in columns.iter_mut().zip(&values) {
            col.push(s);
        }
        rows += 1;
        end = pos.checked_add(len)?;
    }
    if rows < 5 || end - start < data.len() / 2 {
        return None;
    }
    let mut out = Vec::new();
    out.extend((rows as u32).to_le_bytes());
    out.extend((start as u32).to_le_bytes());
    out.extend_from_slice(data.get(..start)?);
    terminated(&mut out, sep);
    let mut parts = template.split(|&b| b == 0);
    out.extend_from_slice(parts.next()?);
    for (mut values, part) in columns.into_iter().zip(parts) {
        column(&mut out, &mut values, padded);
        out.extend_from_slice(part);
    }
    out.extend([0, END]);
    out.extend_from_slice(data.get(end..)?);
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
    if !(5..=MAX_ROWS.min(n / 2)).contains(&rows) || start > n {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    out.extend_from_slice(take(&mut src, start)?);
    let sep = string(&mut src)?;
    let mut budget = (n - start).checked_sub(sep.len().checked_mul(rows - 1)?)?;
    let mut records = vec![Vec::new(); rows];
    let mut cells = 0usize;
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
                if out.len() != n.saturating_sub(src.len()) {
                    return None;
                }
                out.extend_from_slice(src);
                return Some(out);
            }
            STRINGS => {
                cells = cells.checked_add(rows)?;
                if cells > MAX_CELLS {
                    return None;
                }
                for r in &mut records {
                    append(r, string(&mut src)?)?;
                }
            }
            FIXED => {
                cells = cells.checked_add(rows)?;
                if cells > MAX_CELLS {
                    return None;
                }
                let len = take(&mut src, 1)?[0] as usize;
                if len == 0 {
                    return None;
                }
                for r in &mut records {
                    append(r, take(&mut src, len)?)?;
                }
            }
            DICT => {
                cells = cells.checked_add(rows)?;
                if cells > MAX_CELLS {
                    return None;
                }
                let mut dict = Vec::new();
                for _ in 0..take(&mut src, 1)?[0] {
                    dict.push(string(&mut src)?);
                }
                for r in &mut records {
                    append(r, dict.get(take(&mut src, 1)?[0] as usize)?)?;
                }
            }
            SERIES => {
                cells = cells.checked_add(rows)?;
                if cells > MAX_CELLS {
                    return None;
                }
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
                    while value != 0 {
                        pos -= 1;
                        digits[pos] = b'0' + (value % 10) as u8;
                        value /= 10;
                    }
                    while digits.len() - pos < width {
                        pos -= 1;
                        digits[pos] = b'0';
                    }
                    append(r, &digits[pos..])?;
                    num = num.checked_add(step)?;
                }
            }
            DELTAS => {
                cells = cells.checked_add(rows)?;
                if cells > MAX_CELLS {
                    return None;
                }
                let mut value = i64::from_le_bytes(take(&mut src, 8)?.try_into().ok()?);
                let mut digits = [0u8; 20];
                append(&mut records[0], integer_bytes(value, &mut digits))?;
                for row in records.iter_mut().skip(1) {
                    let zigzag = read_varint(&mut src)?;
                    let magnitude = zigzag >> 1;
                    let magnitude = i64::try_from(magnitude).ok()?;
                    let delta = if zigzag & 1 == 0 {
                        magnitude
                    } else {
                        !magnitude
                    };
                    value = value.checked_add(delta)?;
                    append(row, integer_bytes(value, &mut digits))?;
                }
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{restore, transform};

    #[test]
    fn table_keeps_quotes_padded_ids_and_partial_rows() {
        let mut data = b"\0header;note\r\n".to_vec();
        for i in 90..120 {
            data.extend(format!("ID{i:03};\"a;\"\"b\"\"\nend\"\r\n").bytes());
        }
        data.extend(b"ID120;partial");
        let t = super::table(&data, b';').unwrap();
        assert_eq!(restore(&t, data.len()).as_deref(), Some(data.as_slice()));
        data.extend(b"\n");
        assert!(super::table(&data, b';').is_none());
    }

    #[test]
    fn zero_padded_json_progression_is_reversible() {
        let rows: Vec<_> = (0..100)
            .map(|i| format!(r#"{{"id":"item{i:04}"}}"#))
            .collect();
        let input = format!("[{}]", rows.join(","));
        let t = super::transform_with_padding(input.as_bytes(), true).unwrap();
        assert!(t.len() < transform(input.as_bytes()).unwrap().len());
        assert_eq!(restore(&t, input.len()).as_deref(), Some(input.as_bytes()));
    }

    #[test]
    fn template_roundtrips_nested_escaped_and_numeric_columns() {
        let mut input = br#"{"rows":["#.to_vec();
        for i in 0..120i32 {
            if i != 0 {
                input.push(b',');
            }
            let jitter = (i * i * 37) % 1000 - 500;
            input.extend_from_slice(
                format!(
                    r#"{{"id":"X{i:04}","nested":{{"count":{},"note":"comma, brace }} and quote \""}},"score":{},"tag":"{}"}}"#,
                    110 - i,
                    jitter,
                    ["same", "other", "same"][i as usize % 3],
                )
                .as_bytes(),
            );
        }
        input.extend_from_slice(b"]}");
        let transformed = transform(&input).expect("repeated object template should be found");
        assert!(transformed.len() < input.len());
        assert_eq!(
            restore(&transformed, input.len()).as_deref(),
            Some(input.as_slice())
        );
    }
}
