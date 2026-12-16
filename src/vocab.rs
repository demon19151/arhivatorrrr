// Reversible word tokens use byte values absent from the source block. No
// escape marker is needed: a literal source byte can never look like a token.
fn word_byte(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte >= 128
}

fn hash(word: &[u8]) -> usize {
    word.iter().fold(0xcbf29ce484222325u64, |hash, &byte| {
        (hash ^ byte as u64).wrapping_mul(0x100000001b3)
    }) as usize
}

fn has_repeated_words(data: &[u8]) -> bool {
    const SAMPLE: usize = 1024;
    let mut counts = std::collections::HashMap::<usize, (usize, usize)>::new();
    let mut saved = 0usize;
    let mut overhead = 0usize;
    for quarter in 0..4 {
        let start = (data.len() * quarter / 4).min(data.len().saturating_sub(SAMPLE));
        let end = (start + SAMPLE).min(data.len());
        let (mut i, mut previous_end) = (start, start);
        while i < end {
            if !word_byte(data[i]) {
                i += 1;
                continue;
            }
            let word_start = i;
            while i < end && word_byte(data[i]) {
                i += 1;
            }
            let word = &data[word_start..i];
            if !(4..=48).contains(&word.len()) || word_start < previous_end {
                continue;
            }
            previous_end = i;
            let entry = counts.entry(hash(word)).or_insert_with(|| {
                overhead += word.len() + 2;
                (0, word.len())
            });
            if entry.0 > 0 {
                saved += entry.1.saturating_sub(1);
            }
            entry.0 += 1;
        }
    }
    saved > overhead + 24
}

pub fn encode(data: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    if data.len() < 4096 || !has_repeated_words(data) {
        return None;
    }
    let mut used = [false; 256];
    for &byte in data {
        used[byte as usize] = true;
    }
    let tokens: Vec<u8> = (1..=255).filter(|&byte| !used[byte as usize]).collect();
    if tokens.len() < 16 {
        return None;
    }
    let slots = data
        .len()
        .div_ceil(2)
        .next_power_of_two()
        .clamp(256, 1 << 16);
    let mut table = vec![0usize; slots];
    let mut words: Vec<Vec<u8>> = Vec::new();
    let mut counts: Vec<u32> = Vec::new();
    let (mut i, mut letter_bytes) = (0usize, 0usize);
    while i < data.len() {
        if !word_byte(data[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < data.len() && word_byte(data[i]) {
            i += 1;
        }
        let word = &data[start..i];
        letter_bytes += word.len();
        if !(3..=48).contains(&word.len()) {
            continue;
        }
        let mut slot = hash(word) & (slots - 1);
        for _ in 0..slots {
            let entry = table[slot];
            if entry == 0 {
                let index = words.len();
                words.push(word.to_vec());
                counts.push(1);
                table[slot] = index + 1;
                break;
            }
            let index = entry - 1;
            if words[index] == word {
                counts[index] = counts[index].saturating_add(1);
                break;
            }
            slot = (slot + 1) & (slots - 1);
        }
        if i % 32_768 == 0 && words.len() > data.len() / 20 {
            return None;
        }
    }
    if letter_bytes * 2 < data.len() || words.is_empty() {
        return None;
    }
    let mut candidates: Vec<usize> = (0..words.len())
        .filter(|&index| counts[index] > 1 && words[index].len() >= 4)
        .collect();
    candidates.sort_unstable_by_key(|&index| {
        std::cmp::Reverse(counts[index] as u64 * (words[index].len() as u64 - 1))
    });
    candidates.truncate(tokens.len().min(255));
    let mut ids = vec![None; words.len()];
    let mut dictionary = Vec::new();
    for index in candidates {
        let benefit = counts[index] as usize * (words[index].len() - 1);
        if benefit <= words[index].len() + 2 {
            continue;
        }
        let token = tokens[dictionary.len()];
        ids[index] = Some(token);
        dictionary.push((token, index));
    }
    if dictionary.is_empty() {
        return None;
    }

    let mut stream = Vec::with_capacity(data.len());
    i = 0;
    while i < data.len() {
        if word_byte(data[i]) {
            let start = i;
            while i < data.len() && word_byte(data[i]) {
                i += 1;
            }
            let word = &data[start..i];
            let mut id = None;
            if (3..=48).contains(&word.len()) {
                let mut slot = hash(word) & (slots - 1);
                for _ in 0..slots {
                    let entry = table[slot];
                    if entry == 0 {
                        break;
                    }
                    let index = entry - 1;
                    if words[index] == word {
                        id = ids[index];
                        break;
                    }
                    slot = (slot + 1) & (slots - 1);
                }
            }
            if let Some(token) = id {
                stream.push(token);
            } else {
                stream.extend_from_slice(word);
            }
        } else {
            stream.push(data[i]);
            i += 1;
        }
    }
    let mut header = Vec::new();
    header.push(dictionary.len() as u8);
    for &(token, index) in &dictionary {
        header.extend([token, words[index].len() as u8]);
        header.extend_from_slice(&words[index]);
    }
    (stream.len() + header.len() + 5 < data.len()).then_some((stream, header))
}

pub fn restore(stream: &[u8], mut header: &[u8], size: usize) -> Option<Vec<u8>> {
    let count = *header.first()? as usize;
    header = header.get(1..)?;
    if count == 0 || header.len() > size {
        return None;
    }
    let mut dictionary = vec![None; 256];
    let mut ids = [false; 256];
    for _ in 0..count {
        let token = *header.first()?;
        let len = *header.get(1)? as usize;
        header = header.get(2..)?;
        if token == 0 || ids[token as usize] || !(3..=48).contains(&len) {
            return None;
        }
        ids[token as usize] = true;
        dictionary[token as usize] = Some(header.get(..len)?.to_vec());
        header = header.get(len..)?;
    }
    if !header.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(size);
    for &byte in stream.iter() {
        if let Some(word) = &dictionary[byte as usize] {
            if out.len().checked_add(word.len())? > size {
                return None;
            }
            out.extend_from_slice(word);
        } else {
            out.push(byte);
        }
    }
    (out.len() == size).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::{encode, restore};

    #[test]
    fn word_tokens_restore_exact_english_bytes() {
        let data = b"The compression method predicts patterns in English text. ".repeat(800);
        let (stream, header) = encode(&data).unwrap();
        assert!(stream.len() < data.len());
        assert_eq!(
            restore(&stream, &header, data.len()).as_deref(),
            Some(data.as_slice())
        );
    }
}
