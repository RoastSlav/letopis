//! RFC 4648 base32, the alphabet authenticator apps use for TOTP seeds.
//! Encode is unpadded; decode is lenient: upper or lower case, spaces and
//! `-` ignored, trailing `=` accepted and ignored. Anything else is refused.

/// The RFC 4648 alphabet: `A-Z` then `2-7`.
const ALPHABET: [u8; 32] = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Encode bytes as unpadded base32 (RFC 4648 §6, no `=` padding). The string
/// reserves the exact character count from the start — every byte adds 8 bits
/// and every character emits 5 — so it never moves while growing.
pub fn encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in data {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let index = ((buffer >> bits) & 0x1f) as usize;
            out.push(char::from(ALPHABET[index]));
        }
    }
    if bits > 0 {
        let index = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(char::from(ALPHABET[index]));
    }
    out
}

/// Decode base32 back to bytes. Accepts upper or lower case, ignores spaces
/// and `-`, accepts and ignores trailing `=`. `None` for any other character
/// or an impossible length (a single leftover character cannot hold a byte).
pub fn decode(input: &str) -> Option<Vec<u8>> {
    let stripped = input.trim_end_matches('=');
    let mut out = Vec::with_capacity(stripped.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for ch in stripped.chars() {
        if ch == ' ' || ch == '-' {
            continue;
        }
        let value = match ch {
            'A'..='Z' => u32::from(ch as u8 - b'A'),
            'a'..='z' => u32::from(ch as u8 - b'a'),
            '2'..='7' => u32::from(ch as u8 - b'2') + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    // Five leftover bits mean the input length was 1 (mod 8): impossible.
    if bits == 5 {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};

    #[test]
    fn encode_matches_rfc_4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "MY"),
            ("fo", "MZXQ"),
            ("foo", "MZXW6"),
            ("foob", "MZXW6YQ"),
            ("fooba", "MZXW6YTB"),
            ("foobar", "MZXW6YTBOI"),
        ] {
            assert_eq!(encode(input.as_bytes()), expected, "encoding {input:?}");
        }
    }

    #[test]
    fn encode_of_the_rfc_6238_key() {
        assert_eq!(
            encode(b"12345678901234567890"),
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        );
    }

    #[test]
    fn encode_reserves_the_exact_capacity_for_20_bytes() {
        // The RFC 6238 key is 20 bytes: 160 bits are 32 characters exactly —
        // the reservation is the capacity, nothing is moved while growing.
        let encoded = encode(b"12345678901234567890");
        assert_eq!(encoded.len(), 32);
        assert_eq!(encoded.capacity(), 32);
        // 7 bytes are 12 characters: a string grown by pushing ends at capacity
        // 16, so this part pins the reservation, not the doubling.
        let encoded = encode(&[b'a'; 7]);
        assert_eq!(encoded.len(), 12);
        assert_eq!(encoded.capacity(), 12);
    }

    #[test]
    fn decode_round_trips_random_bytes() {
        // A fixed pattern stands in for random bytes: deterministic, every
        // length 0..=40 covered.
        let pattern: Vec<u8> = (0..=40u8)
            .map(|i| i.wrapping_mul(37).wrapping_add(11))
            .collect();
        for len in 0..=pattern.len() {
            let bytes = &pattern[..len];
            let encoded = encode(bytes);
            let decoded = decode(&encoded);
            assert_eq!(decoded, Some(bytes.to_vec()), "round trip of {len} bytes");
            if let Some(back) = decoded {
                assert_eq!(encode(&back), encoded);
            }
        }
    }

    #[test]
    fn decode_ignores_case_spaces_dashes_and_padding() {
        assert_eq!(decode("mzxw6"), Some(b"foo".to_vec()));
        assert_eq!(decode("MZ XW-6="), Some(b"foo".to_vec()));
        assert_eq!(decode("MZXW6YQ======"), Some(b"foob".to_vec()));
        assert_eq!(
            decode("gezdgnbvgy3tqojqgezdgnbvgy3tqojq"),
            Some(b"12345678901234567890".to_vec())
        );
    }

    #[test]
    fn decode_refuses_other_characters() {
        assert_eq!(decode("MZXW6!"), None);
        assert_eq!(decode("1"), None);
        assert_eq!(decode("8"), None);
    }

    #[test]
    fn decode_refuses_an_impossible_length() {
        assert_eq!(decode("M"), None);
    }
}
