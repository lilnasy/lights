//! Hardware addresses. Bulbs get a new IP whenever they rejoin the Wi-Fi, so
//! the MAC is the only stable way to recognise one.

use std::fmt;
use std::str::FromStr;

/// A 48-bit hardware address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mac([u8; 6]);

impl Mac {
    /// From raw bytes.
    pub const fn from_bytes(bytes: [u8; 6]) -> Self {
        Self(bytes)
    }

    /// Lowercase hex without separators, as WiZ bulbs report it: `a1b2c3d4e5f6`.
    pub fn compact(self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// Lowercase with colons: `a1:b2:c3:d4:e5:f6`.
impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g] = self.0;
        write!(f, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{g:02x}")
    }
}

/// The input was not 12 hex digits (colons and dashes are ignored).
#[derive(Debug, PartialEq, Eq)]
pub struct BadMac;

/// Accepts `a1b2c3d4e5f6`, `a1:b2:c3:d4:e5:f6` and `A1-B2-C3-D4-E5-F6`.
impl FromStr for Mac {
    type Err = BadMac;

    fn from_str(text: &str) -> Result<Self, BadMac> {
        let hex: String = text.chars().filter(|c| *c != ':' && *c != '-').collect();
        if hex.len() != 12 {
            return Err(BadMac);
        }
        let mut bytes = [0u8; 6];
        for (byte, pair) in bytes.iter_mut().zip(hex.as_bytes().chunks(2)) {
            *byte = parse_hex_byte(pair)?;
        }
        Ok(Self(bytes))
    }
}

fn parse_hex_byte(pair: &[u8]) -> Result<u8, BadMac> {
    let text = std::str::from_utf8(pair).map_err(|_| BadMac)?;
    u8::from_str_radix(text, 16).map_err(|_| BadMac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_spelling() {
        let mac: Mac = "a1b2c3d4e5f6".parse().unwrap();
        assert_eq!(mac, "A1:B2:C3:D4:E5:F6".parse().unwrap());
        assert_eq!(mac.to_string(), "a1:b2:c3:d4:e5:f6");
        assert_eq!(mac.compact(), "a1b2c3d4e5f6");
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!("a1b2c3d4e5f".parse::<Mac>(), Err(BadMac));
        assert_eq!("a1b2c3d4e5fz".parse::<Mac>(), Err(BadMac));
        assert_eq!("a1b2c3d4e5f600".parse::<Mac>(), Err(BadMac));
    }
}
