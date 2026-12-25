// Lossless template for arrays of objects. Values are borrowed byte slices;
// even quoting, escape sequences, and whitespace are part of the template.
use crate::packed::{self, Packed};
use std::collections::HashMap;

const END: u8 = 0;
const STRINGS: u8 = 1;
const DICT: u8 = 2;
const SERIES: u8 = 3;
const FIXED: u8 = 4;
const DELTAS: u8 = 5;
const BOUNDED: u8 = 6;
const ENTROPY: u8 = 7;
const DECIMAL: u8 = 8;
const DELTA_ENTROPY: u8 = 9;
const TRIM_FRACTION: u8 = 16;
const DECIMAL_RANGE: u8 = 32;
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

// Canonical integers can be written back without any spelling metadata.
// Strings with padding, decimals and alternate spellings keep their bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Numbers {
    Original,
    Packed,
    Entropy,
    Decimal,
    Delta,
}

fn bounded(values: &[&[u8]], limit: usize, mode: Numbers) -> Option<Vec<u8>> {
    if values.len() < 32 || limit <= 13 {
        return None;
    }
    if mode == Numbers::Delta {
        let numbers: Vec<_> = values
            .iter()
            .map(|value| integer(value))
            .collect::<Option<_>>()?;
        let deltas: Vec<_> = numbers
            .windows(2)
            .map(|pair| pair[1].checked_sub(pair[0]))
            .collect::<Option<_>>()?;
        let delta_min = *deltas.iter().min()?;
        let delta_max = *deltas.iter().max()?;
        let delta_span = u8::try_from(delta_max.checked_sub(delta_min)?).ok()?;
        let coded = packed::entropy_encode(
            u32::from(delta_span),
            deltas
                .iter()
                .map(|&delta| u32::try_from(delta.checked_sub(delta_min).unwrap()).unwrap()),
            limit.saturating_sub(22),
        )?;
        let mut out = vec![DELTA_ENTROPY];
        out.extend(numbers[0].to_le_bytes());
        out.extend(delta_min.to_le_bytes());
        out.push(delta_span);
        out.extend((coded.len() as u32).to_le_bytes());
        out.extend(coded);
        return (out.len() < limit).then_some(out);
    }
    let first = integer(values[0])?;
    let (mut min, mut max) = (first, first);
    let mut numbers = Vec::with_capacity(values.len());
    numbers.push(first);
    for value in &values[1..] {
        let value = integer(value)?;
        numbers.push(value);
        min = min.min(value);
        max = max.max(value);
    }
    let span_i64 = max.checked_sub(min)?;
    let Ok(span) = u32::try_from(span_i64) else {
        return None;
    };
    let packing = Packed::new(span, values.len());
    let offsets = numbers
        .iter()
        .map(|&value| u32::try_from(value - min).unwrap());
    let mut best = if 13 + packing.len() < limit {
        let mut out = vec![BOUNDED];
        out.extend(min.to_le_bytes());
        out.extend(span.to_le_bytes());
        packing.write(&mut out, offsets.clone());
        Some(out)
    } else {
        None
    };
    if matches!(mode, Numbers::Entropy | Numbers::Decimal) && span <= u32::from(u8::MAX) {
        let budget = best.as_ref().map_or(limit, Vec::len).saturating_sub(14);
        if let Some(coded) = packed::entropy_encode(
            span,
            numbers
                .iter()
                .map(|&value| u32::try_from(value - min).unwrap()),
            budget,
        ) {
            let mut out = vec![ENTROPY];
            out.extend(min.to_le_bytes());
            out.push(span as u8);
            out.extend((coded.len() as u32).to_le_bytes());
            out.extend(coded);
            if out.len() < best.as_ref().map_or(limit, Vec::len) {
                best = Some(out);
            }
        }
    }
    best.filter(|candidate| candidate.len() < limit)
}

fn terminated(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(value);
    out.push(0);
}

// Keep the spelling of decimal values: parse digits only and recognize
// either a fixed fractional width or trimming down to at least one digit.
fn decimal(value: &[u8]) -> Option<(i64, usize, bool)> {
    let negative = value.first() == Some(&b'-');
    let digits = &value[usize::from(negative)..];
    let point = digits.iter().position(|&byte| byte == b'.')?;
    let whole = &digits[..point];
    let fraction = &digits[point + 1..];
    if whole.is_empty()
        || (whole.len() > 1 && whole[0] == b'0')
        || !(1..=9).contains(&fraction.len())
        || whole.len() + fraction.len() > 18
    {
        return None;
    }
    let width = fraction.len();
    let magnitude = number(whole)? * 10i64.pow(width as u32) + number(fraction)?;
    if negative && magnitude == 0 {
        return None;
    }
    Some((
        if negative { -magnitude } else { magnitude },
        width,
        width > 1 && fraction.last() == Some(&b'0'),
    ))
}

fn decimal_column(values: &[&[u8]]) -> Option<Vec<u8>> {
    if values.len() < 16 {
        return None;
    }
    decimal(values[0])?;
    decimal(values[1])?;
    let mut parsed = Vec::with_capacity(values.len());
    let (mut low_width, mut width) = (9, 0);
    let mut trailing_zeros = false;
    for value in values {
        let (scaled, digits, padded) = decimal(value)?;
        low_width = low_width.min(digits);
        width = width.max(digits);
        trailing_zeros |= padded;
        parsed.push((scaled, digits));
    }
    let trim = low_width != width;
    if trim && trailing_zeros {
        return None;
    }

    let scaled =
        |&(value, digits): &(i64, usize)| value.checked_mul(10i64.pow((width - digits) as u32));
    let first = scaled(&parsed[0])?;
    let step = scaled(&parsed[1])?.checked_sub(first)?;
    let (mut min, mut max) = (first, first);
    let mut expected = Some(first);
    let mut series = true;
    let mut column = Vec::with_capacity(values.len());
    for value in parsed.iter().map(scaled) {
        let value = value?;
        min = min.min(value);
        max = max.max(value);
        series &= expected == Some(value);
        expected = expected.and_then(|previous| previous.checked_add(step));
        column.push(value);
    }
    let mut flags = width as u8 | if trim { TRIM_FRACTION } else { 0 };
    if series {
        let mut out = vec![DECIMAL, flags];
        out.extend(first.to_le_bytes());
        out.extend(step.to_le_bytes());
        return Some(out);
    }
    let span = u32::try_from(max.checked_sub(min)?).ok()?;
    let packing = Packed::new(span, values.len());
    if 14 + packing.len() >= values.iter().map(|value| value.len()).sum() {
        return None;
    }
    flags |= DECIMAL_RANGE;
    let mut out = vec![DECIMAL, flags];
    out.extend(min.to_le_bytes());
    out.extend(span.to_le_bytes());
    packing.write(
        &mut out,
        column.into_iter().map(|value| (value - min) as u32),
    );
    Some(out)
}

// Literal fragments surround each column. Strip common affixes without
// splitting a decimal run, so e.g. user009@example.org ... user100@... works.
fn column(out: &mut Vec<u8>, values: &mut [&[u8]], padded: bool, numbers: Numbers) {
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
    let start = out.len();
    let decimal = if numbers == Numbers::Decimal {
        decimal_column(values)
    } else {
        None
    };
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
            raw = delta;
        }
        if numbers != Numbers::Original {
            if let Some(packed) = bounded(values, raw.len(), numbers) {
                raw = packed;
            }
        }
        out.extend(raw);
    }
    out.extend_from_slice(&first[first.len() - right..]);
    if let Some(decimal) = decimal.filter(|buf| buf.len() + 1 < out.len() - start) {
        out.truncate(start);
        out.push(0);
        out.extend(decimal);
    }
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
        column(&mut out, &mut values, true, Numbers::Original);
    }
    out.extend([0, END]);
    out.extend_from_slice(&data[end - eol.len()..]);
    // Mixed line endings or a partial multiline field must fall back intact.
    (out.len() < data.len() && restore(&out, data.len()).as_deref() == Some(data)).then_some(out)
}

// Numbered lines are a one-column template. Keep the prefix and suffix of
// each line verbatim, including a possible CR before LF.
pub fn numbered_lines(data: &[u8]) -> Option<Vec<u8>> {
    let mut lines = data.split_inclusive(|&byte| byte == b'\n');
    let first = lines.next()?.strip_suffix(b"\n")?;
    let second = lines.next()?.strip_suffix(b"\n")?;
    if first == second || first.len() > 2048 {
        return None;
    }
    let shared = first.iter().zip(second).take_while(|(a, b)| a == b).count();
    let left = shared
        - first[..shared]
            .iter()
            .rev()
            .take_while(|b| b.is_ascii_digit())
            .count();
    let digits = first[left..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    let prefix = &first[..left];
    let suffix = &first[left + digits..];
    if digits == 0 || prefix.contains(&0) || suffix.contains(&0) {
        return None;
    }
    let (mut end, mut values) = (0, Vec::new());
    for line in data.split_inclusive(|&byte| byte == b'\n').take(MAX_ROWS) {
        let Some(value) = line
            .strip_suffix(b"\n")
            .and_then(|line| line.strip_prefix(prefix))
            .and_then(|line| line.strip_suffix(suffix))
        else {
            break;
        };
        if !(1..=18).contains(&value.len()) || !value.iter().all(u8::is_ascii_digit) {
            break;
        }
        values.push(value);
        end += line.len();
    }
    if values.len() < 8 || end < data.len() / 2 {
        return None;
    }
    let (width, base, step) = progression(&values, true)?;
    let mut out = Vec::new();
    out.extend((values.len() as u32).to_le_bytes());
    out.extend(0u32.to_le_bytes());
    terminated(&mut out, b"\n");
    terminated(&mut out, prefix);
    out.extend([SERIES, width as u8]);
    out.extend(base.to_le_bytes());
    out.extend(step.to_le_bytes());
    terminated(&mut out, suffix);
    out.push(END);
    out.extend_from_slice(&data[end - 1..]);
    (out.len() < data.len()).then_some(out)
}

struct Template<'a> {
    prefix: &'a [u8],
    suffix: &'a [u8],
    separator: &'a [u8],
    layout: Vec<u8>,
    columns: Vec<Vec<&'a [u8]>>,
    rows: usize,
}

fn template(data: &[u8]) -> Option<Template<'_>> {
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
    Some(Template {
        prefix: &data[..start],
        suffix: &data[end..],
        separator: sep,
        layout: template,
        columns,
        rows,
    })
}

impl Template<'_> {
    fn encode(&self, size: usize, padded: bool, numbers: Numbers) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        out.extend((self.rows as u32).to_le_bytes());
        out.extend((self.prefix.len() as u32).to_le_bytes());
        out.extend_from_slice(self.prefix);
        terminated(&mut out, self.separator);
        let mut parts = self.layout.split(|&b| b == 0);
        out.extend_from_slice(parts.next()?);
        let mut values = Vec::with_capacity(self.rows);
        for (col, part) in self.columns.iter().zip(parts) {
            values.clear();
            values.extend_from_slice(col);
            column(&mut out, &mut values, padded, numbers);
            out.extend_from_slice(part);
        }
        out.extend([0, END]);
        out.extend_from_slice(self.suffix);
        (out.len() < size).then_some(out)
    }
}

pub fn variants(data: &[u8]) -> [Option<Vec<u8>>; 6] {
    let Some(parsed) = template(data) else {
        return [None, None, None, None, None, None];
    };
    let original = parsed.encode(data.len(), false, Numbers::Original);
    let padded = data
        .windows(2)
        .any(|p| p[0] == b'0' && p[1].is_ascii_digit());
    let alternate = if padded {
        parsed
            .encode(data.len(), true, Numbers::Original)
            .filter(|buf| Some(buf) != original.as_ref())
    } else {
        None
    };
    let packed = parsed
        .encode(data.len(), true, Numbers::Packed)
        .filter(|buf| Some(buf) != original.as_ref() && Some(buf) != alternate.as_ref());
    let entropy = (parsed.rows >= 128)
        .then(|| parsed.encode(data.len(), true, Numbers::Entropy))
        .flatten()
        .filter(|buf| {
            [original.as_ref(), alternate.as_ref(), packed.as_ref()]
                .into_iter()
                .flatten()
                .all(|other| buf != other)
        });
    let decimal = (parsed.rows >= 16
        && parsed
            .columns
            .iter()
            .any(|col| decimal(col[0]).is_some() && decimal(col[1]).is_some()))
    .then(|| parsed.encode(data.len(), true, Numbers::Decimal))
    .flatten()
    .filter(|buf| {
        [
            original.as_ref(),
            alternate.as_ref(),
            packed.as_ref(),
            entropy.as_ref(),
        ]
        .into_iter()
        .flatten()
        .all(|other| buf != other)
    });
    let delta = (parsed.rows >= 128)
        .then(|| parsed.encode(data.len(), true, Numbers::Delta))
        .flatten()
        .filter(|buf| {
            [
                original.as_ref(),
                alternate.as_ref(),
                packed.as_ref(),
                entropy.as_ref(),
                decimal.as_ref(),
            ]
            .into_iter()
            .flatten()
            .all(|other| buf != other)
        });
    [original, alternate, packed, entropy, decimal, delta]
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

fn decimal_bytes(value: i64, width: usize, trim: bool, buffer: &mut [u8; 22]) -> &[u8] {
    let mut pos = buffer.len();
    let mut magnitude = value.unsigned_abs();
    for _ in 0..width {
        pos -= 1;
        buffer[pos] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
    }
    let mut end = buffer.len();
    if trim {
        while end > pos + 1 && buffer[end - 1] == b'0' {
            end -= 1;
        }
    }
    pos -= 1;
    buffer[pos] = b'.';
    loop {
        pos -= 1;
        buffer[pos] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
        if magnitude == 0 {
            break;
        }
    }
    if value < 0 {
        pos -= 1;
        buffer[pos] = b'-';
    }
    &buffer[pos..end]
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
            BOUNDED | ENTROPY => {
                cells = cells.checked_add(rows)?;
                if cells > MAX_CELLS {
                    return None;
                }
                let base = i64::from_le_bytes(take(&mut src, 8)?.try_into().ok()?);
                let mut records = records.iter_mut();
                let mut digits = [0; 20];
                let put = |offset| {
                    let value = base.checked_add(i64::from(offset))?;
                    append(records.next()?, integer_bytes(value, &mut digits))
                };
                if tag == ENTROPY {
                    let span = u32::from(take(&mut src, 1)?[0]);
                    let len = u32::from_le_bytes(take(&mut src, 4)?.try_into().ok()?) as usize;
                    let payload = take(&mut src, len)?;
                    packed::entropy_decode(span, rows, payload, put)?;
                } else {
                    let span = u32::from_le_bytes(take(&mut src, 4)?.try_into().ok()?);
                    Packed::new(span, rows).read(&mut src, put)?;
                }
            }
            DELTA_ENTROPY => {
                cells = cells.checked_add(rows)?;
                if cells > MAX_CELLS {
                    return None;
                }
                let mut value = i64::from_le_bytes(take(&mut src, 8)?.try_into().ok()?);
                let delta_min = i64::from_le_bytes(take(&mut src, 8)?.try_into().ok()?);
                let span = u32::from(take(&mut src, 1)?[0]);
                let coded_len = u32::from_le_bytes(take(&mut src, 4)?.try_into().ok()?) as usize;
                let coded = take(&mut src, coded_len)?;
                let mut buffer = [0; 20];
                append(&mut records[0], integer_bytes(value, &mut buffer))?;
                let mut remaining = records.iter_mut().skip(1);
                packed::entropy_decode(span, rows - 1, coded, |offset| {
                    value = value.checked_add(delta_min.checked_add(i64::from(offset))?)?;
                    append(remaining.next()?, integer_bytes(value, &mut buffer))
                })?;
            }
            DECIMAL => {
                cells = cells.checked_add(rows)?;
                if cells > MAX_CELLS {
                    return None;
                }
                let flags = take(&mut src, 1)?[0];
                let width = (flags & 15) as usize;
                if flags & !(15 | TRIM_FRACTION | DECIMAL_RANGE) != 0 || !(1..=9).contains(&width) {
                    return None;
                }
                let trim = flags & TRIM_FRACTION != 0;
                let base = i64::from_le_bytes(take(&mut src, 8)?.try_into().ok()?);
                let mut buffer = [0; 22];
                if flags & DECIMAL_RANGE != 0 {
                    let span = u32::from_le_bytes(take(&mut src, 4)?.try_into().ok()?);
                    let mut records = records.iter_mut();
                    Packed::new(span, rows).read(&mut src, |digit| {
                        let value = base.checked_add(i64::from(digit))?;
                        append(
                            records.next()?,
                            decimal_bytes(value, width, trim, &mut buffer),
                        )
                    })?;
                } else {
                    let step = i64::from_le_bytes(take(&mut src, 8)?.try_into().ok()?);
                    let mut value = base;
                    for (index, record) in records.iter_mut().enumerate() {
                        if index != 0 {
                            value = value.checked_add(step)?;
                        }
                        append(record, decimal_bytes(value, width, trim, &mut buffer))?;
                    }
                }
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{restore, variants};

    #[test]
    fn skewed_signed_deltas_preserve_canonical_integers() {
        let mut value = -600i64;
        let mut rows = Vec::new();
        for i in 0..512 {
            value += if i % 17 == 0 { -3 } else { 1 };
            rows.push(format!(r#"{{"id":{i},"value":{value},"label":"001"}}"#));
        }
        let input = format!("[{}]", rows.join(","));
        let candidates = variants(input.as_bytes());
        let best = candidates[5].as_ref().expect("delta entropy candidate");
        assert_eq!(
            restore(best, input.len()).as_deref(),
            Some(input.as_bytes())
        );
        assert!(restore(&best[..best.len() - 1], input.len()).is_none());
    }

    #[test]
    fn frequent_small_deltas_beat_wide_integer_range() {
        let mut current = -2_000_000_000i64;
        let mut values = Vec::new();
        for i in 0..4096 {
            current = current.wrapping_add(if i % 13 == 0 { -2 } else { 1 });
            values.push(current);
        }
        let refs: Vec<_> = values.iter().map(|value| value.to_string()).collect();
        let slices: Vec<_> = refs.iter().map(|value| value.as_bytes()).collect();
        let raw: usize = slices.iter().map(|value| value.len()).sum();
        let packed = super::bounded(&slices, raw, super::Numbers::Packed).unwrap();
        assert_eq!(packed[0], super::BOUNDED);
        assert!(packed.len() < raw);
        let input = format!(
            "[{}]",
            refs.iter()
                .map(|value| format!(r#"{{"value":{value}}}"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        let template = super::variants(input.as_bytes())
            .into_iter()
            .flatten()
            .min_by_key(Vec::len)
            .unwrap();
        assert_eq!(
            super::restore(&template, input.len()).as_deref(),
            Some(input.as_bytes())
        );
    }

    #[test]
    fn big_integer_column_uses_delta_entropy_without_overflow() {
        let mut value = i64::from(i32::MAX) + 8_000_000;
        let mut refs = Vec::new();
        for i in 0..2048 {
            value += if i % 19 == 0 { 8 } else { 1 };
            refs.push(value.to_string());
        }
        let slices: Vec<_> = refs.iter().map(|value| value.as_bytes()).collect();
        let raw = slices.iter().map(|value| value.len()).sum();
        let _packed = super::bounded(&slices, raw, super::Numbers::Packed).unwrap();
        let input = format!(
            "[{}]",
            refs.iter()
                .map(|value| format!(r#"{{"value":{value}}}"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        let candidates = variants(input.as_bytes());
        let best = candidates[5]
            .as_ref()
            .expect("big integer delta entropy candidate");
        assert_eq!(
            restore(best, input.len()).as_deref(),
            Some(input.as_bytes())
        );
    }

    #[test]
    fn numbered_lines_restore_padded_counters_crlf_and_tail() {
        let mut data = Vec::new();
        for i in 992..1012 {
            data.extend(format!("Frame {i:03}: ready.\r\n").bytes());
        }
        data.extend_from_slice(b"Frame 1012: partial");
        let template = super::numbered_lines(&data).unwrap();
        assert_eq!(
            restore(&template, data.len()).as_deref(),
            Some(data.as_slice())
        );
        data[7] = b'7';
        assert!(super::numbered_lines(&data).is_none());
    }

    #[test]
    fn decimal_columns_preserve_fraction_width_and_numeric_spelling() {
        let mut rows = Vec::new();
        for i in 0..320i64 {
            let mut buffer = [0; 22];
            let series =
                std::str::from_utf8(super::decimal_bytes(i * 137 - 7380, 2, true, &mut buffer))
                    .unwrap();
            let fraction = (i * 17 + i * i) % 293;
            rows.push(format!(
                r#"{{"when":{series},"price":12.{fraction:03},"literal":-0.0,"exponent":1.25E+2}}"#
            ));
        }
        let data = format!("[\r\n{}\r\n]", rows.join(",\r\n"));
        let [_, _, _, _, decimal, _] = variants(data.as_bytes());
        let decimal = decimal.expect("decimal columns should be packed");
        assert_eq!(
            restore(&decimal, data.len()).as_deref(),
            Some(data.as_bytes())
        );
        assert!(restore(&decimal[..decimal.len() - 1], data.len()).is_none());
        assert!(super::decimal(b"-0.00").is_none());
        assert!(super::decimal(b"1.25E+2").is_none());
    }

    #[test]
    fn skewed_signed_columns_restore_exact_json() {
        let mut data = String::from("[\n");
        for i in 0..512 {
            if i != 0 {
                data.push_str(",\n");
            }
            let reading = if i % 19 == 0 { i % 127 } else { i % 3 - 2 };
            data.push_str(&format!(
                r#"  {{"id":{i}, "reading":{reading}, "literal":"0007"}}"#
            ));
        }
        data.push_str("\n]\r\n");
        let candidates = variants(data.as_bytes());
        let entropy = candidates[3].as_ref().unwrap();
        assert_eq!(
            restore(entropy, data.len()).as_deref(),
            Some(data.as_bytes())
        );
    }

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
        let [original, padded, ..] = variants(input.as_bytes());
        let t = padded.unwrap();
        assert!(t.len() < original.unwrap().len());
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
        let [original, _, packed, ..] = variants(&input);
        let transformed = original.expect("repeated object template should be found");
        assert!(transformed.len() < input.len());
        assert_eq!(
            restore(&transformed, input.len()).as_deref(),
            Some(input.as_slice())
        );
        let packed = packed.expect("bounded numeric column should be packed");
        assert!(packed.len() < transformed.len());
        assert_eq!(
            restore(&packed, input.len()).as_deref(),
            Some(input.as_slice())
        );
    }
}
