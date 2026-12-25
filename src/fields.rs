use std::collections::HashMap;

// Transpose records without parsing or reformatting their values. Preserve the
// first and last partial records (including any binary prefix) verbatim.
fn boundaries(data: &[u8], sep: u8, json: bool) -> impl Iterator<Item = usize> + '_ {
    let (mut quoted, mut escape) = (false, false);
    data.iter().enumerate().filter_map(move |(i, &b)| {
        if escape {
            escape = false
        } else if json && quoted && b == b'\\' {
            escape = true
        } else if b == b'"' {
            quoted = !quoted
        } else if !quoted && b == sep {
            return Some(i + 1);
        }
        None
    })
}

// JSON arrays with repeated objects have a fixed number of comma-delimited
// fields per object. Count commas at every depth, including nested objects.
fn json_width(data: &[u8]) -> Option<usize> {
    let (mut depth, mut width) = (0usize, 1);
    let (mut quoted, mut escape) = (false, false);
    for &c in data {
        if escape {
            escape = false;
            continue;
        }
        if quoted && c == b'\\' {
            escape = true;
            continue;
        }
        if c == b'"' {
            quoted = !quoted;
            continue;
        }
        if quoted {
            continue;
        }
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(width);
                }
            }
            b',' => width += 1,
            _ => {}
        }
    }
    None
}

pub fn transpose(d: &[u8], param: u8) -> Option<Vec<u8>> {
    let json = param == 0;
    let sep = if json { b',' } else { param };
    let (start, cols) = if json {
        let start = d.iter().position(|&x| x == b'{')?;
        (start, json_width(&d[start..])?)
    } else {
        let start = d.iter().position(|&x| x == 10)? + 1;
        let end = d[start..].iter().position(|&x| x == 10)? + start;
        (start, boundaries(&d[start..end], sep, false).count() + 1)
    };
    if !(2..=128).contains(&cols) {
        return None;
    }
    let mut fields = vec![Vec::new(); cols];
    let mut rows = 0u32;
    let mut end = start;
    if json {
        let mut cuts = boundaries(&d[start..], sep, true);
        let mut row = Vec::with_capacity(cols);
        loop {
            row.clear();
            row.extend(cuts.by_ref().take(cols));
            if row.len() != cols {
                break;
            }
            for (field, &cut) in fields.iter_mut().zip(&row) {
                field.extend_from_slice(&d[end..start + cut]);
                end = start + cut
            }
            rows += 1;
        }
    } else {
        for line in d[start..].split_inclusive(|&x| x == 10) {
            if !line.ends_with(b"\n") {
                break;
            }
            let mut cuts = boundaries(line, sep, false);
            let mut prev = 0;
            for field in &mut fields[..cols - 1] {
                let next = cuts.next()?;
                field.extend_from_slice(&line[prev..next]);
                prev = next
            }
            if cuts.next().is_some() {
                return None;
            }
            fields[cols - 1].extend_from_slice(&line[prev..]);
            end += line.len();
            rows += 1;
        }
    }
    if rows < 5 {
        return None;
    }
    let mut out = Vec::with_capacity(d.len() + 9);
    out.extend((start as u32).to_le_bytes());
    out.extend(rows.to_le_bytes());
    out.push(cols as u8);
    out.extend(&d[..start]);
    for field in fields {
        out.extend(field)
    }
    out.extend(&d[end..]);
    Some(out)
}

pub fn restore(d: &[u8], param: u8) -> Option<Vec<u8>> {
    let start = u32::from_le_bytes(d.get(..4)?.try_into().ok()?) as usize;
    let rows = u32::from_le_bytes(d.get(4..8)?.try_into().ok()?) as usize;
    let cols = *d.get(8)? as usize;
    let d = &d[9..];
    if !(2..=128).contains(&cols) || rows < 5 || rows > d.len() / cols {
        return None;
    }
    let mut out = d.get(..start)?.to_vec();
    let mut rest = &d[start..];
    let mut streams = Vec::new();
    for col in 0..cols {
        let sep = if param == 0 {
            b','
        } else if col + 1 == cols {
            10
        } else {
            param
        };
        let len = if sep == 10 {
            rest.iter()
                .enumerate()
                .filter(|(_, x)| **x == 10)
                .nth(rows - 1)?
                .0
                + 1
        } else {
            boundaries(rest, sep, param == 0).nth(rows - 1)?
        };
        streams.push((&rest[..len], sep));
        rest = &rest[len..];
    }
    for _ in 0..rows {
        for (stream, sep) in &mut streams {
            let len = if *sep == 10 {
                stream.iter().position(|&x| x == 10)? + 1
            } else {
                boundaries(stream, *sep, param == 0).next()?
            };
            out.extend_from_slice(&stream[..len]);
            *stream = &stream[len..];
        }
    }
    out.extend(rest);
    Some(out)
}

// Replace repeated complete CSV fields with byte values absent from the
// source. Delimiters, quotes, line endings, and every non-replaced field stay
// in the stream exactly as they appeared in the input.
pub fn dictionary_encode(data: &[u8], sep: u8) -> Option<(Vec<u8>, Vec<u8>)> {
    let (ranges, rows, cols) = csv_fields(data, sep)?;
    if rows < 8 || !(2..=128).contains(&cols) {
        return None;
    }

    let mut used = [false; 256];
    for &byte in data {
        used[byte as usize] = true;
    }
    let tokens: Vec<u8> = (1..=255)
        .filter(|&byte| {
            !used[byte as usize] && byte != sep && !matches!(byte, b'"' | b'\r' | b'\n')
        })
        .collect();
    if tokens.is_empty() {
        return None;
    }

    let mut counts: HashMap<&[u8], u32> = HashMap::new();
    for &(start, end) in &ranges {
        let value = &data[start..end];
        if !value.is_empty() && value.len() <= u16::MAX as usize {
            *counts.entry(value).or_default() += 1;
        }
    }
    let mut candidates: Vec<(&[u8], u32)> = counts
        .into_iter()
        .filter(|(value, count)| {
            value.len() >= 2
                && *count >= 2
                && (*count as usize) * (value.len() - 1) > value.len() + 3
        })
        .collect();
    // HashMap iteration order is randomized. Resolve ties by field bytes so
    // the same input always receives the same dictionary and archive size.
    let saving =
        |(value, count): &(&[u8], u32)| *count as usize * (value.len() - 1) - value.len() - 3;
    candidates.sort_unstable_by(|a, b| saving(b).cmp(&saving(a)).then_with(|| a.0.cmp(b.0)));
    candidates.truncate(tokens.len().min(255));
    if candidates.is_empty() {
        return None;
    }

    let mut dictionary: HashMap<&[u8], u8> = HashMap::new();
    let mut header = Vec::new();
    header.push(candidates.len() as u8);
    for ((value, _), &token) in candidates.iter().zip(&tokens) {
        dictionary.insert(*value, token);
        header.push(token);
        header.extend((value.len() as u16).to_le_bytes());
        header.extend_from_slice(value);
    }

    let mut stream = Vec::with_capacity(data.len());
    let mut previous = 0;
    for &(start, end) in &ranges {
        stream.extend_from_slice(&data[previous..start]);
        if let Some(&token) = dictionary.get(&data[start..end]) {
            stream.push(token);
        } else {
            stream.extend_from_slice(&data[start..end]);
        }
        previous = end;
    }
    stream.extend_from_slice(&data[previous..]);
    (stream.len() + header.len() + 13 < data.len()).then_some((stream, header))
}

pub fn dictionary_restore(stream: &[u8], mut header: &[u8], size: usize) -> Option<Vec<u8>> {
    let count = *header.first()? as usize;
    header = header.get(1..)?;
    if count == 0 || count > 255 || header.len() > size {
        return None;
    }

    let mut dictionary = vec![None; 256];
    let mut ids = [false; 256];
    for _ in 0..count {
        let token = *header.first()?;
        let length = u16::from_le_bytes(header.get(1..3)?.try_into().ok()?) as usize;
        header = header.get(3..)?;
        if token == 0 || ids[token as usize] || length < 2 {
            return None;
        }
        ids[token as usize] = true;
        dictionary[token as usize] = Some(header.get(..length)?.to_vec());
        header = header.get(length..)?;
    }
    if !header.is_empty() {
        return None;
    }

    let mut out = Vec::with_capacity(size);
    for &byte in stream {
        if let Some(value) = &dictionary[byte as usize] {
            if out.len().checked_add(value.len())? > size {
                return None;
            }
            out.extend_from_slice(value);
        } else {
            out.push(byte);
        }
    }
    (out.len() == size).then_some(out)
}

type CsvFieldRanges = (Vec<(usize, usize)>, usize, usize);

pub(crate) fn csv_fields(data: &[u8], sep: u8) -> Option<CsvFieldRanges> {
    if data.is_empty() {
        return None;
    }
    let mut ranges = Vec::new();
    let (mut field_start, mut field_count, mut rows) = (0usize, 0usize, 0usize);
    let mut columns = None;
    let mut quoted = false;
    let mut i = 0usize;
    while i < data.len() {
        match data[i] {
            b'"' => {
                if quoted && data.get(i + 1) == Some(&b'"') {
                    i += 2;
                } else {
                    quoted = !quoted;
                    i += 1;
                }
            }
            byte if byte == sep && !quoted => {
                ranges.push((field_start, i));
                field_count += 1;
                i += 1;
                field_start = i;
            }
            b'\n' if !quoted => {
                let end = if i > field_start && data[i - 1] == b'\r' {
                    i - 1
                } else {
                    i
                };
                ranges.push((field_start, end));
                field_count += 1;
                columns = match columns {
                    Some(expected) if expected != field_count => return None,
                    _ => Some(field_count),
                };
                rows += 1;
                field_count = 0;
                i += 1;
                field_start = i;
            }
            _ => i += 1,
        }
    }
    if quoted {
        return None;
    }
    if field_start < data.len() || field_count > 0 {
        ranges.push((field_start, data.len()));
        field_count += 1;
        columns = match columns {
            Some(expected) if expected != field_count => return None,
            _ => Some(field_count),
        };
        rows += 1;
    }
    Some((ranges, rows, columns?))
}
// Predict a decimal run from the last number following the same punctuation
// or field name. Modular arithmetic keeps leading zeros and run lengths intact.
pub fn numbers<const RESTORE: bool>(data: &mut [u8]) -> usize {
    let mut last = vec![0u64; 16384];
    let mut history = 0u64;
    let mut i = 0;
    let mut hits = 0;
    while i < data.len() {
        if !data[i].is_ascii_digit() {
            history = history << 8 | data[i] as u64;
            i += 1;
            continue;
        }
        let start = i;
        let mut value = 0u64;
        let mut modulus = 1;
        while i < data.len() && data[i].is_ascii_digit() && i - start < 18 {
            value = value * 10 + (data[i] - b'0') as u64;
            modulus *= 10;
            i += 1;
        }
        let slot = (history.wrapping_mul(0x9e3779b97f4a7c15) >> 50) as usize;
        let prediction = last[slot] % modulus;
        let mut transformed = if RESTORE {
            (value + prediction) % modulus
        } else {
            (value + modulus - prediction) % modulus
        };
        if prediction > 0 && transformed <= 1 {
            hits += 1
        }
        last[slot] = if RESTORE { transformed } else { value };
        for digit in data[start..i].iter_mut().rev() {
            *digit = b'0' + (transformed % 10) as u8;
            transformed /= 10
        }
        history = history << 8 | b'#' as u64;
    }
    hits
}

#[cfg(test)]
mod dictionary_tests {
    use super::{dictionary_encode, dictionary_restore};

    #[test]
    fn csv_dictionary_preserves_quotes_and_line_endings() {
        let data = b"id,country,note\r\n1,Canada,\"same, note\"\r\n2,Canada,\"same, note\"\r\n3,Canada,\"same, note\"\r\n4,Canada,\"same, note\"\r\n5,Canada,\"same, note\"\r\n6,Canada,\"same, note\"\r\n7,Canada,\"same, note\"\r\n8,Canada,\"same, note\"\r\n";
        let (stream, header) = dictionary_encode(data, b',').unwrap();
        assert!(stream.len() < data.len());
        assert_eq!(
            dictionary_restore(&stream, &header, data.len()).as_deref(),
            Some(data.as_slice())
        );
    }
}
