//! Hex decoding for the key material in Home Assistant's HomeKit state file.

/// The bytes spelled by `text` (two hex digits per byte, either case).
/// `None` for odd lengths or non-hex characters.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let digits = text.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    // Digit by digit: `u8::from_str_radix` would accept a leading `+`.
    digits
        .chunks(2)
        .map(|pair| match pair {
            [high, low] => Some(nibble(*high)? << 4 | nibble(*low)?),
            _ => None,
        })
        .collect()
}

fn nibble(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
}

/// Exactly 32 bytes of hex (an Ed25519 key), or `None`.
pub fn decode32(text: &str) -> Option<[u8; 32]> {
    decode(text)?.try_into().ok()
}

/// Lowercase hex, for building fake state files in tests.
#[cfg(test)]
pub fn encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_either_case() {
        assert_eq!(decode("00ff7Fa0"), Some(vec![0x00, 0xff, 0x7f, 0xa0]));
        assert_eq!(decode(""), Some(vec![]));
    }

    #[test]
    fn rejects_odd_lengths_and_non_hex() {
        assert_eq!(decode("abc"), None);
        assert_eq!(decode("zz"), None);
        assert_eq!(decode("+1"), None);
    }

    #[test]
    fn decode32_requires_exactly_32_bytes() {
        assert_eq!(decode32(&encode(&[5; 32])), Some([5; 32]));
        assert_eq!(decode32(&encode(&[5; 31])), None);
    }
}
