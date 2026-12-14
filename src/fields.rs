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
