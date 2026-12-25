// A low-cardinality word stream and its intervening separators have very
// different distributions. Code their indices in two adaptive binary trees.
use crate::model::{self, Range};
use std::collections::HashMap;

const MAX_WORDS: usize = 4096;
const MAX_GAPS: usize = 128;

fn word(b: u8) -> bool {
    b.is_ascii_alphabetic() || b >= 128
}

#[derive(Default, Clone)]
struct Counts([u32; 2]);

impl Counts {
    fn bit<const READ: bool>(&mut self, coder: &mut Range, actual: usize) -> Option<usize> {
        let [a, b] = self.0;
        let p = ((u64::from(b) * 2 + 1) << 15) / u64::from(a + b + 1);
        let bit = coder.bit::<READ>(p.clamp(1, 65535) as u32, actual)?;
        self.0[bit] += 1;
        Some(bit)
    }
}

struct Alphabet {
    entries: Vec<Vec<u8>>,
    counts: Vec<Counts>,
}

impl Alphabet {
    fn new(entries: Vec<Vec<u8>>) -> Self {
        let counts = vec![Counts::default(); entries.len()];
        Self { entries, counts }
    }

    fn symbol<const READ: bool>(&mut self, coder: &mut Range, id: usize) -> Option<&[u8]> {
        let (mut lo, mut hi) = (0, self.entries.len());
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if self.counts[mid].bit::<READ>(coder, usize::from(id >= mid))? == 1 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Some(&self.entries[lo])
    }
}

pub fn encode(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut ids = HashMap::new();
    let mut entries = [Vec::new(), Vec::new()];
    let mut symbols = Vec::new();
    let mut dict = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let start = i;
        let is_word = word(data[i]);
        i += 1;
        while i < data.len() && word(data[i]) == is_word {
            i += 1;
        }
        if i - start > 255 {
            return None;
        }
        let upper = data[start].is_ascii_uppercase();
        let mut key = [0u8; 255];
        let key = &mut key[..i - start];
        key.copy_from_slice(&data[start..i]);
        key[0].make_ascii_lowercase();
        let list = &mut entries[is_word as usize];
        let id = if let Some(&id) = ids.get(&*key) {
            id
        } else {
            if list.len() >= if is_word { MAX_WORDS } else { MAX_GAPS } {
                return None;
            }
            let id = list.len();
            list.push(key.to_vec());
            ids.insert(key.to_vec(), id);
            id
        };
        symbols.push((id as u16, upper));
    }
    if entries[0].is_empty() || entries[1].is_empty() || entries[1].len() * 12 > symbols.len() {
        return None;
    }
    for list in &entries {
        dict.extend((list.len() as u16).to_le_bytes());
        for entry in list {
            dict.push(entry.len() as u8);
            dict.extend(entry);
        }
    }
    if dict.len() > data.len() / 2 {
        return None;
    }
    let compressed = model::text_compact_encode(&dict, limit.checked_sub(9)?)?;
    let mut out = vec![word(data[0]) as u8];
    out.extend((dict.len() as u32).to_le_bytes());
    out.extend((compressed.len() as u32).to_le_bytes());
    out.extend(compressed);
    let mut alphabets = entries.map(Alphabet::new);
    let mut case = [Counts::default(), Counts::default()];
    let mut after_break = true;
    let mut kind = out[0] as usize;
    let mut coder = Range::new::<false>(&[])?;
    for (id, upper) in symbols {
        let entry = alphabets[kind].symbol::<false>(&mut coder, id as usize)?;
        if kind == 0 {
            after_break = entry != b" ";
        } else if entry[0].is_ascii_lowercase() {
            case[after_break as usize].bit::<false>(&mut coder, upper as usize)?;
        }
        kind ^= 1;
    }
    out.extend(coder.finish::<false>()?);
    (out.len() < limit).then_some(out)
}

fn alphabet(dict: &mut &[u8], max: usize) -> Option<Alphabet> {
    let (count, rest) = dict.split_at_checked(2)?;
    let count = u16::from_le_bytes(count.try_into().ok()?) as usize;
    if !(1..=max).contains(&count) {
        return None;
    }
    *dict = rest;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let (&len, rest) = dict.split_first()?;
        if len == 0 {
            return None;
        }
        let (entry, rest) = rest.split_at_checked(len as usize)?;
        *dict = rest;
        entries.push(entry.to_vec());
    }
    Some(Alphabet::new(entries))
}

pub fn decode(payload: &[u8], n: usize) -> Option<Vec<u8>> {
    let mut kind = *payload.first()? as usize;
    let len = u32::from_le_bytes(payload.get(1..5)?.try_into().ok()?) as usize;
    let coded = u32::from_le_bytes(payload.get(5..9)?.try_into().ok()?) as usize;
    if kind > 1 || len > n / 2 {
        return None;
    }
    let (compressed, stream) = payload.get(9..)?.split_at_checked(coded)?;
    let mut bytes = vec![0; len];
    model::text_compact::<true>(&mut bytes, compressed)?;
    let mut dict = bytes.as_slice();
    let mut alphabets = [
        alphabet(&mut dict, MAX_GAPS)?,
        alphabet(&mut dict, MAX_WORDS)?,
    ];
    if !dict.is_empty() {
        return None;
    }
    let mut case = [Counts::default(), Counts::default()];
    let mut after_break = true;
    let mut coder = Range::new::<true>(stream)?;
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let entry = alphabets[kind].symbol::<true>(&mut coder, 0)?;
        if entry.len() > n - out.len() {
            return None;
        }
        let start = out.len();
        out.extend_from_slice(entry);
        if kind == 0 {
            after_break = entry != b" ";
        } else if entry[0].is_ascii_lowercase()
            && case[after_break as usize].bit::<true>(&mut coder, 0)? == 1
        {
            out[start].make_ascii_uppercase();
        }
        kind ^= 1;
    }
    coder.finish::<true>()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};
    #[test]
    fn keeps_capitalization_mixed_bytes_and_separators() {
        let mut d = "\tHello hello!\r\nПривет, мир. HELLO\n"
            .repeat(50)
            .into_bytes();
        d.extend([0, 255, 128]);
        let p = encode(&d, d.len()).unwrap();
        assert!(decode(&p, d.len()).is_some_and(|x| x == d));
        assert!(decode(&p[..p.len() - 1], d.len()).is_none());
    }
}
