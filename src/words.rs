// A low-cardinality word stream and its intervening separators have very
// different distributions. Code their indices in two adaptive binary trees.
use crate::model::{self, Range};
use std::collections::HashMap;

const MAX_WORDS: usize = 4096;
const MAX_GAPS: usize = 128;
const FRONT_CODED: u8 = 4;
const LINE_CONTEXT: u8 = 8;
const LINE_POSITIONS: usize = 32;
const UNICODE_CASE: u8 = 32;

fn word(b: u8) -> bool {
    b.is_ascii_alphabetic() || b >= 128
}

fn first_len(byte: u8) -> usize {
    if byte < 0x80 {
        1
    } else {
        byte.leading_ones() as usize
    }
}

fn mapped_first(data: &[u8], upper: bool) -> Option<[u8; 4]> {
    let first = *data.first()?;
    let len = if first < 0x80 {
        1
    } else if first & 0xe0 == 0xc0 {
        2
    } else if first & 0xf0 == 0xe0 {
        3
    } else if first & 0xf8 == 0xf0 {
        4
    } else {
        return None;
    };
    let text = std::str::from_utf8(data.get(..len)?).ok()?;
    let mut chars = text.chars();
    let character = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let mut encoded = [0; 4];
    let character = if upper {
        let mut mapped = character.to_uppercase();
        let result = mapped.next()?;
        if mapped.next().is_some() {
            return None;
        }
        result
    } else {
        let mut mapped = character.to_lowercase();
        let result = mapped.next()?;
        if mapped.next().is_some() {
            return None;
        }
        result
    };
    if character.len_utf8() != len {
        return None;
    }
    character.encode_utf8(&mut encoded);
    Some(encoded)
}

fn normalize_first(data: &[u8], scratch: &mut [u8; 255]) -> (bool, bool) {
    if data[0].is_ascii_uppercase() {
        scratch[..data.len()].copy_from_slice(data);
        scratch[0].make_ascii_lowercase();
        return (true, true);
    }
    if let Some(mapped) = mapped_first(data, false) {
        let len = first_len(data[0]);
        if mapped[..len] != data[..len] {
            scratch[..data.len()].copy_from_slice(data);
            scratch[..len].copy_from_slice(&mapped[..len]);
            let upper = mapped_first(data, true).is_some_and(|upper| upper[..len] == data[..len]);
            return (true, upper);
        }
    }
    (false, false)
}

fn caseable_first(data: &[u8]) -> bool {
    data.first().is_some_and(u8::is_ascii_lowercase)
        || mapped_first(data, true)
            .is_some_and(|mapped| mapped[..first_len(data[0])] != data[..first_len(data[0])])
}

fn uppercase_first(data: &mut [u8]) {
    if let Some(first) = data.first_mut().filter(|byte| byte.is_ascii_lowercase()) {
        first.make_ascii_uppercase();
        return;
    }
    let Some(mapped) = mapped_first(data, true) else {
        return;
    };
    let len = first_len(data[0]);
    data[..len].copy_from_slice(&mapped[..len]);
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
        let id = symbol::<READ>(coder, &mut self.counts, id)?;
        self.entries.get(id).map(Vec::as_slice)
    }
}

fn symbol<const READ: bool>(coder: &mut Range, counts: &mut [Counts], id: usize) -> Option<usize> {
    let (mut low, mut high) = (0, counts.len());
    while high - low > 1 {
        let mid = (low + high) / 2;
        if counts[mid].bit::<READ>(coder, usize::from(id >= mid))? == 1 {
            low = mid;
        } else {
            high = mid;
        }
    }
    Some(low)
}

// Line breaks are rare at the start of a line and more likely near its end.
// Each word position predicts separators independently of the word dictionary.
struct Lines {
    counts: Vec<Counts>,
    gap_count: usize,
    position: usize,
}

impl Lines {
    fn new(gap_count: usize) -> Self {
        Self {
            counts: vec![Counts::default(); LINE_POSITIONS * gap_count],
            gap_count,
            position: 0,
        }
    }

    fn gap<'a, const READ: bool>(
        &mut self,
        coder: &mut Range,
        gaps: &'a [Vec<u8>],
        id: usize,
    ) -> Option<&'a [u8]> {
        let start = self.position * self.gap_count;
        let id = symbol::<READ>(coder, &mut self.counts[start..start + self.gap_count], id)?;
        let gap = &gaps[id];
        self.position = if gap.contains(&b'\n') {
            0
        } else {
            (self.position + 1).min(LINE_POSITIONS - 1)
        };
        Some(gap)
    }
}

pub fn encode(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut ids = HashMap::new();
    let mut entries = [Vec::new(), Vec::new()];
    let mut symbols = Vec::new();
    let mut i = 0;
    let mut lowercase = [0u8; 255];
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
        let (changed, upper) = normalize_first(&data[start..i], &mut lowercase);
        let key = if changed {
            &lowercase[..i - start]
        } else {
            &data[start..i]
        };
        let list = &mut entries[is_word as usize];
        let id = if let Some(&id) = ids.get(key) {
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
    let kind = word(data[0]) as usize;
    let mut best = encode_variant(&entries, &symbols, kind, data.len(), limit, false);
    // A second pass pays off when the dictionary itself is substantial.
    if entries[1].len() >= 64 {
        let mut remap = [Vec::new(), Vec::new()];
        for (list, remap) in entries.iter_mut().zip(&mut remap) {
            let mut indexed: Vec<_> = std::mem::take(list).into_iter().enumerate().collect();
            indexed.sort_unstable_by(|a, b| a.1.cmp(&b.1));
            remap.resize(indexed.len(), 0);
            for (new, (old, entry)) in indexed.into_iter().enumerate() {
                remap[old] = new as u16;
                list.push(entry);
            }
        }
        for (index, (id, _)) in symbols.iter_mut().enumerate() {
            *id = remap[kind ^ (index & 1)][*id as usize];
        }
        let room = best.as_ref().map_or(limit, Vec::len);
        if let Some(front) = encode_variant(&entries, &symbols, kind, data.len(), room, true) {
            best = Some(front);
        }
    }
    best.filter(|candidate| candidate.len() < limit)
}

fn encode_variant(
    entries: &[Vec<Vec<u8>>; 2],
    symbols: &[(u16, bool)],
    kind: usize,
    size: usize,
    limit: usize,
    front: bool,
) -> Option<Vec<u8>> {
    let mut dict = Vec::new();
    for list in entries {
        dict.extend((list.len() as u16).to_le_bytes());
        let mut previous: &[u8] = &[];
        for entry in list {
            let shared = if front {
                let shared = previous
                    .iter()
                    .zip(entry)
                    .take_while(|(a, b)| a == b)
                    .count();
                dict.push(shared as u8);
                shared
            } else {
                0
            };
            dict.push((entry.len() - shared) as u8);
            dict.extend(&entry[shared..]);
            previous = entry;
        }
    }
    if dict.len() > size / 2 {
        return None;
    }
    let compressed = model::text_compact_encode(&dict, limit.checked_sub(13)?)?;
    let mut out = vec![kind as u8 | UNICODE_CASE | if front { FRONT_CODED } else { 0 }];
    out.extend((dict.len() as u32).to_le_bytes());
    out.extend((compressed.len() as u32).to_le_bytes());
    out.extend(compressed);
    let room = limit.checked_sub(out.len())?;
    let plain = encode_symbols(entries, symbols, kind, room, false);
    let line_stream = symbols.len() >= 2048
        && (2..=24).contains(&entries[0].len())
        && entries[0].iter().any(|gap| gap.contains(&b'\n'));
    if line_stream {
        let room = plain.as_ref().map_or(room, Vec::len);
        if let Some(stream) = encode_symbols(entries, symbols, kind, room, true) {
            out[0] |= LINE_CONTEXT;
            out.extend(stream);
            return Some(out);
        }
    }
    out.extend(plain?);
    Some(out)
}

fn encode_symbols(
    entries: &[Vec<Vec<u8>>; 2],
    symbols: &[(u16, bool)],
    mut kind: usize,
    limit: usize,
    line_context: bool,
) -> Option<Vec<u8>> {
    let mut alphabets = entries.clone().map(Alphabet::new);
    let mut case = [Counts::default(), Counts::default()];
    let mut after_break = true;
    let mut coder = Range::new::<false>(&[])?;
    let mut lines = line_context.then(|| Lines::new(entries[0].len()));
    for (i, &(id, upper)) in symbols.iter().enumerate() {
        if i % 128 == 0 && coder.bytes_written() + 4 >= limit {
            return None;
        }
        let entry = match (kind, &mut lines) {
            (0, Some(lines)) => lines.gap::<false>(&mut coder, &entries[0], id as usize)?,
            _ => alphabets[kind].symbol::<false>(&mut coder, id as usize)?,
        };
        if kind == 0 {
            after_break = entry != b" ";
        } else if caseable_first(entry) {
            case[after_break as usize].bit::<false>(&mut coder, upper as usize)?;
        }
        kind ^= 1;
    }
    let stream = coder.finish::<false>()?;
    (stream.len() < limit).then_some(stream)
}

fn alphabet(dict: &mut &[u8], max: usize, front: bool) -> Option<Alphabet> {
    let (count, rest) = dict.split_at_checked(2)?;
    let count = u16::from_le_bytes(count.try_into().ok()?) as usize;
    if !(1..=max).contains(&count) {
        return None;
    }
    *dict = rest;
    let mut entries: Vec<Vec<u8>> = Vec::with_capacity(count);
    for _ in 0..count {
        let prefix = if front {
            let (&shared, rest) = dict.split_first()?;
            *dict = rest;
            let previous = entries.last().map_or(&[][..], Vec::as_slice);
            previous.get(..shared as usize)?
        } else {
            &[]
        };
        let (&len, rest) = dict.split_first()?;
        if !(1..=255).contains(&(len as usize + prefix.len())) {
            return None;
        }
        let (suffix, rest) = rest.split_at_checked(len as usize)?;
        *dict = rest;
        let mut entry = prefix.to_vec();
        entry.extend_from_slice(suffix);
        entries.push(entry);
    }
    Some(Alphabet::new(entries))
}

pub fn decode(payload: &[u8], n: usize) -> Option<Vec<u8>> {
    let flags = *payload.first()?;
    let mut kind = (flags & 1) as usize;
    let len = u32::from_le_bytes(payload.get(1..5)?.try_into().ok()?) as usize;
    let coded = u32::from_le_bytes(payload.get(5..9)?.try_into().ok()?) as usize;
    if flags & !(1 | FRONT_CODED | LINE_CONTEXT | UNICODE_CASE) != 0 || len > n / 2 {
        return None;
    }
    let (compressed, stream) = payload.get(9..)?.split_at_checked(coded)?;
    let mut bytes = vec![0; len];
    model::text_compact::<true>(&mut bytes, compressed)?;
    let mut dict = bytes.as_slice();
    let front = flags & FRONT_CODED != 0;
    let mut alphabets = [
        alphabet(&mut dict, MAX_GAPS, front)?,
        alphabet(&mut dict, MAX_WORDS, front)?,
    ];
    if !dict.is_empty() {
        return None;
    }
    let mut case = [Counts::default(), Counts::default()];
    let mut after_break = true;
    let mut coder = Range::new::<true>(stream)?;
    let mut out = Vec::with_capacity(n);
    let mut lines = (flags & LINE_CONTEXT != 0).then(|| Lines::new(alphabets[0].entries.len()));
    while out.len() < n {
        let entry = match (kind, &mut lines) {
            (0, Some(lines)) => lines.gap::<true>(&mut coder, &alphabets[0].entries, 0)?,
            _ => alphabets[kind].symbol::<true>(&mut coder, 0)?,
        };
        if entry.len() > n - out.len() {
            return None;
        }
        let start = out.len();
        out.extend_from_slice(entry);
        if kind == 0 {
            after_break = entry != b" ";
        } else if if flags & UNICODE_CASE != 0 {
            caseable_first(entry)
        } else {
            entry[0].is_ascii_lowercase()
        } && case[after_break as usize].bit::<true>(&mut coder, 0)? == 1
        {
            uppercase_first(&mut out[start..start + entry.len()]);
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
    fn line_model_preserves_mixed_endings_and_trailing_word() {
        let mut data = Vec::new();
        for row in 0..500 {
            for word in 0..8 + row % 5 {
                if word != 0 {
                    data.push(b' ');
                }
                data.extend_from_slice([b"alpha".as_slice(), b"beta", b"gamma"][(word + row) % 3]);
            }
            data.extend_from_slice(if row % 3 == 0 { b"!\r\n" } else { b".\n" });
        }
        data.extend_from_slice(b"end");
        let coded = encode(&data, data.len()).unwrap();
        assert_ne!(coded[0] & super::LINE_CONTEXT, 0);
        assert_eq!(decode(&coded, data.len()).as_deref(), Some(data.as_slice()));
        assert!(decode(&coded[..coded.len() - 1], data.len()).is_none());
    }

    #[test]
    fn front_dictionary_restores_prefixes_and_case() {
        let entries = [
            vec![b" ".to_vec()],
            vec![b"arch".to_vec(), b"archive".to_vec()],
        ];
        let symbols = [(0, true), (0, false), (1, false), (0, false)].repeat(50);
        let original = b"Arch archive ".repeat(50);
        let encoded =
            super::encode_variant(&entries, &symbols, 1, original.len(), original.len(), true)
                .unwrap();
        assert_eq!(decode(&encoded, original.len()), Some(original));
    }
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
