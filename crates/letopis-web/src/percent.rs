//! Percent-encoding for the values that go into a URL or a cookie: the RFC 3986 unreserved set (`A-Za-z0-9-._~`) passes through,
//! every other byte becomes `%XX` in uppercase hex. Hand-written, the same
//! style as [`crate::cookie`]; no new dependency. The flash cookie and the
//! settings index's section links both use it.

/// The uppercase hex digits the encoder writes.
const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Percent-encode `text`: bytes outside the unreserved set become `%XX`.
#[must_use]
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::encode;

    /// 1. The unreserved set passes through; everything else becomes `%XX`.
    #[test]
    fn the_unreserved_set_passes_and_the_rest_encodes() {
        assert_eq!(encode("aB3-._~"), "aB3-._~");
        assert_eq!(encode("a b"), "a%20b");
        assert_eq!(encode("é"), "%C3%A9");
        assert_eq!(encode("<>\";=\n"), "%3C%3E%22%3B%3D%0A");
    }
}
