// A small fixed English vocabulary. Code zero is the escape marker; its next
// byte is copied literally. Other codes are unambiguous tokens, including for
// binary/non-English input, and require no per-block dictionary header.
const WORDS: &[&[u8]] = &[
    b" the",
    b"The",
    b" and",
    b"ing",
    b"ion",
    b" of",
    b" to",
    b" in",
    b" is",
    b"er",
    b"re",
    b" an",
    b" of the",
    b"tion",
    b" for",
    b" with",
    b"that",
    b" on",
    b"ed",
    b" a",
    b" as",
    b" or",
    b" by",
    b" from",
    b" be",
    b" are",
    b" this",
    b"ing ",
    b" to the",
    b" of a",
    b" and the",
    b" in the",
    b" has",
    b" have",
    b" at",
    b" was",
    b" not",
    b" it",
    b"ent",
    b"ment",
    b"al",
    b"ly",
    b"es",
    b"ion ",
    b"com",
    b"ter",
    b"ver",
    b"con",
    b"pro",
    b"pre",
    b" re",
    b"st",
    b"le",
    b"The ",
    b" and ",
    b" that ",
    b"of the ",
    b"to the ",
    b"in the ",
    b" is a ",
    b" are ",
    b" with the ",
    b" for the ",
    b" method",
    b" text",
    b" file",
    b" data",
    b" compression",
    b" pattern",
    b" English",
    b" bytes",
    b"tion ",
    b"ing the",
    b" and a",
    b" of this",
    b" to be",
    b" it is",
    b", ",
    b". ",
    b"\r\n",
    b"\n",
];

pub fn encode(data: &[u8]) -> Option<Vec<u8>> {
    if !(4096..=262_144).contains(&data.len()) {
        return None;
    }
    // Only compare tokens with the same initial byte. The order of WORDS is
    // part of the archive format, and still breaks ties of equal length.
    static INDEX: std::sync::OnceLock<[Vec<usize>; 256]> = std::sync::OnceLock::new();
    let index = INDEX.get_or_init(|| {
        let mut buckets: [Vec<usize>; 256] = std::array::from_fn(|_| Vec::new());
        for (id, word) in WORDS.iter().enumerate() {
            buckets[word[0] as usize].push(id);
        }
        for ids in &mut buckets {
            ids.sort_by_key(|&id| std::cmp::Reverse(WORDS[id].len()));
        }
        buckets
    });
    let mut tokens = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        if let Some(&id) = index[data[i] as usize]
            .iter()
            .find(|&&id| data[i..].starts_with(WORDS[id]))
        {
            tokens.push(id as u8 + 1);
            i += WORDS[id].len();
        } else {
            if data[i] == 0 || data[i] as usize <= WORDS.len() {
                tokens.extend([0, data[i]]);
            } else {
                tokens.push(data[i]);
            }
            i += 1;
        }
    }
    (tokens.len() * 100 < data.len() * 99).then_some(tokens)
}

pub fn restore(tokens: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(size);
    let mut i = 0usize;
    while i < tokens.len() {
        let code = tokens[i] as usize;
        i += 1;
        if code == 0 {
            out.push(*tokens.get(i)?);
            i += 1;
        } else if code <= WORDS.len() {
            out.extend_from_slice(WORDS.get(code - 1)?);
        } else {
            out.push(code as u8);
        }
        if out.len() > size {
            return None;
        }
    }
    (out.len() == size).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::{encode, restore};

    #[test]
    fn fixed_word_tokens_restore_exact_english_and_utf8_bytes() {
        let data = b"The compression method predicts patterns in English text.\r\n".repeat(800);
        let tokens = encode(&data).unwrap();
        assert!(tokens.len() < data.len());
        assert_eq!(
            restore(&tokens, data.len()).as_deref(),
            Some(data.as_slice())
        );

        let mixed = b"The text has UTF-8: \xd0\xb6 and the word text.\r\n".repeat(200);
        let tokens = encode(&mixed).unwrap();
        assert_eq!(
            restore(&tokens, mixed.len()).as_deref(),
            Some(mixed.as_slice())
        );
    }
}
