//! TXT record encoding (RFC 6763 §6): each pair becomes one length-prefixed
//! `key=value` string, in the order given.

use std::fmt;
use std::io;

use crate::Txt;

/// Encoded TXT rdata, ready to hand to mDNSResponder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TxtRecord {
    bytes: Vec<u8>,
    size: u16,
}

/// Why a TXT record cannot be encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TxtError {
    /// A key is empty or contains `=` (RFC 6763 §6.4).
    BadKey(String),
    /// The `key=value` string for this key exceeds 255 bytes.
    EntryTooLong(String),
    /// The whole record exceeds the 65535 bytes dns_sd accepts.
    TooLong(usize),
}

impl TxtRecord {
    /// Encode `txt`. An empty list becomes a single empty string, the form
    /// RFC 6763 §6.1 requires for "no data".
    pub(crate) fn encode(txt: &Txt) -> Result<Self, TxtError> {
        let mut bytes = Vec::new();
        for (key, value) in txt {
            push_entry(&mut bytes, key, value)?;
        }
        if bytes.is_empty() {
            bytes.push(0);
        }
        let size = u16::try_from(bytes.len()).map_err(|_| TxtError::TooLong(bytes.len()))?;
        Ok(Self { bytes, size })
    }

    /// The rdata.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The rdata length, as dns_sd takes it.
    pub(crate) fn size(&self) -> u16 {
        self.size
    }
}

fn push_entry(out: &mut Vec<u8>, key: &str, value: &str) -> Result<(), TxtError> {
    if key.is_empty() || key.contains('=') {
        return Err(TxtError::BadKey(key.to_owned()));
    }
    let length = key.len() + 1 + value.len();
    let prefix = u8::try_from(length).map_err(|_| TxtError::EntryTooLong(key.to_owned()))?;
    out.push(prefix);
    out.extend_from_slice(key.as_bytes());
    out.push(b'=');
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

impl fmt::Display for TxtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadKey(key) => write!(f, "TXT key {key:?} is empty or contains '='"),
            Self::EntryTooLong(key) => write!(f, "TXT entry {key:?} is longer than 255 bytes"),
            Self::TooLong(size) => write!(f, "TXT record is {size} bytes, over 65535"),
        }
    }
}

impl std::error::Error for TxtError {}

impl From<TxtError> for io::Error {
    fn from(err: TxtError) -> Self {
        Self::new(io::ErrorKind::InvalidInput, err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txt(pairs: &[(&str, &str)]) -> Txt {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    // Vectors: python-zeroconf 0.148.0 (as shipped in Home Assistant's container),
    // `ServiceInfo(..., properties=...).text`, with HAP-python's key order.
    #[test]
    fn hap_shaped_record_matches_zeroconf() {
        let record = TxtRecord::encode(&txt(&[
            ("md", "Test Bridge"),
            ("pv", "1.1"),
            ("id", "AA:BB:CC:DD:EE:FF"),
            ("c#", "130"),
            ("s#", "1"),
            ("ff", "0"),
            ("ci", "2"),
            ("sf", "0"),
            ("sh", "Ab12Cd=="),
        ]))
        .unwrap();
        let expected = hex(concat!(
            "0e6d643d54657374204272696467650670763d312e311469643d41413a42423a",
            "43433a44443a45453a46460663233d3133300473233d310466663d300463693d",
            "320473663d300b73683d4162313243643d3d"
        ));
        assert_eq!(record.as_bytes(), expected);
        assert_eq!(usize::from(record.size()), expected.len());
    }

    #[test]
    fn empty_value_equals_in_value_and_utf8_match_zeroconf() {
        let cases = [
            (txt(&[("k", "")]), "026b3d"),
            (txt(&[("a", "b=c")]), "05613d623d63"),
            (txt(&[("name", "Lámpara")]), "0d6e616d653d4cc3a16d70617261"),
        ];
        for (input, expected) in cases {
            assert_eq!(TxtRecord::encode(&input).unwrap().as_bytes(), hex(expected));
        }
    }

    #[test]
    fn no_pairs_is_one_empty_string() {
        let record = TxtRecord::encode(&Txt::new()).unwrap();
        assert_eq!(record.as_bytes(), [0]);
        assert_eq!(record.size(), 1);
    }

    #[test]
    fn entry_limit_is_255_bytes() {
        let fits = txt(&[("k", &"v".repeat(253))]);
        assert_eq!(TxtRecord::encode(&fits).unwrap().as_bytes()[0], 255);
        let over = txt(&[("k", &"v".repeat(254))]);
        assert_eq!(
            TxtRecord::encode(&over),
            Err(TxtError::EntryTooLong("k".into()))
        );
    }

    #[test]
    fn bad_keys_are_rejected() {
        assert_eq!(
            TxtRecord::encode(&txt(&[("", "x")])),
            Err(TxtError::BadKey(String::new()))
        );
        assert_eq!(
            TxtRecord::encode(&txt(&[("a=b", "x")])),
            Err(TxtError::BadKey("a=b".into()))
        );
    }

    #[test]
    fn record_limit_is_65535_bytes() {
        let entry = ("k".to_owned(), "v".repeat(253));
        let over: Txt = vec![entry; 257];
        assert_eq!(TxtRecord::encode(&over), Err(TxtError::TooLong(257 * 256)));
    }

    #[test]
    fn errors_are_invalid_input() {
        let err = io::Error::from(TxtError::BadKey(String::new()));
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
