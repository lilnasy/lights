//! Text encodings: hex (the store file), base64 (Bonjour `sh`) and
//! base36 (the `X-HM://` setup URI). Small enough not to need crates.

/// Lowercase hex, as Home Assistant's state file writes keys.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Parse exactly `N` bytes of hex (either case).
pub(crate) fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digits = text.as_bytes();
    if digits.len() != 2 * N {
        return None;
    }
    let (pairs, _) = digits.as_chunks::<2>();
    let mut out = [0u8; N];
    for (byte, [high, low]) in out.iter_mut().zip(pairs) {
        let value = char::from(*high).to_digit(16)? * 16 + char::from(*low).to_digit(16)?;
        *byte = u8::try_from(value).ok()?;
    }
    Some(out)
}

/// Standard base64 with `=` padding.
pub(crate) fn base64(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let [a, b, c] = [0, 1, 2].map(|i| u32::from(chunk.get(i).copied().unwrap_or(0)));
        let group = (a << 16) | (b << 8) | c;
        for position in 0..4 {
            if position <= chunk.len() {
                out.push(base64_digit((group >> (18 - 6 * position)) & 0x3F));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_digit(value: u32) -> char {
    let ascii = match value {
        0..=25 => value + u32::from(b'A'),
        26..=51 => value - 26 + u32::from(b'a'),
        52..=61 => value - 52 + u32::from(b'0'),
        62 => u32::from(b'+'),
        _ => u32::from(b'/'),
    };
    char::from_u32(ascii).unwrap_or('/')
}

/// Uppercase base36 without leading zeros (`0` for zero).
pub(crate) fn base36(mut value: u64) -> String {
    let mut digits = Vec::new();
    loop {
        let digit = u32::try_from(value % 36).unwrap_or(0);
        digits.push(
            char::from_digit(digit, 36)
                .unwrap_or('0')
                .to_ascii_uppercase(),
        );
        value /= 36;
        if value == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        assert_eq!(hex(&[0x00, 0xAB, 0x7F]), "00ab7f");
        assert_eq!(unhex::<3>("00AB7f"), Some([0x00, 0xAB, 0x7F]));
        assert_eq!(unhex::<3>("00ab7"), None);
        assert_eq!(unhex::<1>("zz"), None);
    }

    #[test]
    fn base64_matches_rfc_4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(&[0xFB, 0xFF]), "+/8=");
    }

    #[test]
    fn base36_is_uppercase() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "Z");
        assert_eq!(base36(123_456_789), "21I3V9");
    }
}
