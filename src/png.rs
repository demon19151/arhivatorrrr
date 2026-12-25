// Common PNG layout: IHDR, one IDAT, IEND. Keep IDAT verbatim. The
// deterministic chunk headers and checksums are cheaper to regenerate.
const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
const OVERHEAD: usize = 57;

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend(name);
    out.extend(data);
    out.extend(crc32fast::hash(&out[start..]).to_be_bytes());
}

pub fn encode(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(SIG) || data.len() <= OVERHEAD {
        return None;
    }
    let size = data.len() - OVERHEAD;
    if data.get(8..16)? != b"\x00\x00\x00\x0dIHDR"
        || data.get(33..37)? != (size as u32).to_be_bytes()
        || data.get(37..41)? != b"IDAT"
    {
        return None;
    }
    let mut payload = data.get(16..29)?.to_vec();
    payload.extend(data.get(41..41 + size)?);
    (decode(&payload, data.len())? == data).then_some(payload)
}

pub fn decode(payload: &[u8], n: usize) -> Option<Vec<u8>> {
    if payload.len() <= 13 || payload.len().checked_add(OVERHEAD - 13)? != n {
        return None;
    }
    let (ihdr, idat) = payload.split_at(13);
    let mut out = Vec::with_capacity(n);
    out.extend(SIG);
    chunk(&mut out, b"IHDR", ihdr);
    chunk(&mut out, b"IDAT", idat);
    chunk(&mut out, b"IEND", &[]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{chunk, decode, encode, SIG};

    #[test]
    fn preserves_idat_and_checksums() {
        let mut data = SIG.to_vec();
        chunk(&mut data, b"IHDR", &[13; 13]);
        chunk(&mut data, b"IDAT", b"unchanged data");
        chunk(&mut data, b"IEND", b"");
        let payload = encode(&data).unwrap();
        assert_eq!(decode(&payload, data.len()), Some(data.clone()));
        *data.last_mut().unwrap() ^= 1;
        assert!(encode(&data).is_none());
    }
}
