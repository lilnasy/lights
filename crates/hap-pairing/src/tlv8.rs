//! TLV8, the tag-length-value encoding of every pairing message.
//!
//! Values longer than 255 bytes are split into consecutive 255-byte
//! fragments with the same tag; a decoder joins consecutive items of the same
//! tag back together (as pyhap's `tlv.py` does). Lists separate entries with
//! an empty [`tag::SEPARATOR`] item.

/// Item tags used by pair-setup, pair-verify and `/pairings`.
pub(crate) mod tag {
    /// Pair-setup method or `/pairings` request type.
    pub(crate) const METHOD: u8 = 0x00;
    /// Pairing identifier (device id or controller id).
    pub(crate) const IDENTIFIER: u8 = 0x01;
    /// SRP salt.
    pub(crate) const SALT: u8 = 0x02;
    /// SRP or Curve25519 or Ed25519 public key.
    pub(crate) const PUBLIC_KEY: u8 = 0x03;
    /// SRP proof.
    pub(crate) const PROOF: u8 = 0x04;
    /// ChaCha20-Poly1305 sealed sub-TLV.
    pub(crate) const ENCRYPTED_DATA: u8 = 0x05;
    /// Message number: M1, M2, ...
    pub(crate) const STATE: u8 = 0x06;
    /// `kTLVError_*` code.
    pub(crate) const ERROR: u8 = 0x07;
    /// Ed25519 signature.
    pub(crate) const SIGNATURE: u8 = 0x0A;
    /// Pairing permissions: bit 0 set = admin.
    pub(crate) const PERMISSIONS: u8 = 0x0B;
    /// Separates list entries.
    pub(crate) const SEPARATOR: u8 = 0xFF;
}

/// `kTLVError_*` codes the accessory sends back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Malformed or out-of-order request.
    Unknown = 0x01,
    /// Wrong setup code, bad signature or unknown controller.
    Authentication = 0x02,
    /// No room for another pairing.
    MaxPeers = 0x04,
    /// Too many failed pair-setup attempts.
    MaxTries = 0x05,
    /// Already paired: pair-setup is closed.
    Unavailable = 0x06,
}

/// The longest value one TLV8 item can carry.
const FRAGMENT: usize = 255;

/// Encode `items` in order, fragmenting long values.
pub(crate) fn encode(items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(tag, value) in items {
        let mut chunks = value.chunks(FRAGMENT);
        // An empty value is still one item with length 0.
        push(&mut out, tag, chunks.next().unwrap_or_default());
        for chunk in chunks {
            push(&mut out, tag, chunk);
        }
    }
    out
}

fn push(out: &mut Vec<u8>, tag: u8, chunk: &[u8]) {
    out.push(tag);
    out.push(u8::try_from(chunk.len()).unwrap_or(u8::MAX));
    out.extend_from_slice(chunk);
}

/// The response that refuses a request: `state` and an error code.
pub(crate) fn refusal(state: u8, why: Refusal) -> Vec<u8> {
    encode(&[(tag::STATE, &[state]), (tag::ERROR, &[why as u8])])
}

/// A TLV8 body whose length bytes do not add up.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Malformed;

/// A decoded message: items in order, fragments joined.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Items(Vec<(u8, Vec<u8>)>);

impl Items {
    /// The first value with `tag`.
    pub(crate) fn get(&self, tag: u8) -> Option<&[u8]> {
        self.0
            .iter()
            .find(|(t, _)| *t == tag)
            .map(|(_, value)| value.as_slice())
    }

    /// The first value with `tag`, which must be exactly `N` bytes long.
    pub(crate) fn get_array<const N: usize>(&self, tag: u8) -> Option<[u8; N]> {
        self.get(tag)?.try_into().ok()
    }

    /// The one-byte value of `tag` (state, method, permissions).
    pub(crate) fn get_byte(&self, tag: u8) -> Option<u8> {
        self.get_array::<1>(tag).map(|[byte]| byte)
    }
}

/// Decode a whole body.
pub(crate) fn decode(bytes: &[u8]) -> Result<Items, Malformed> {
    let mut items: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut rest = bytes;
    while let [tag, length, tail @ ..] = rest {
        let length = usize::from(*length);
        let value = tail.get(..length).ok_or(Malformed)?;
        match items.last_mut() {
            Some((last, joined)) if last == tag => joined.extend_from_slice(value),
            _ => items.push((*tag, value.to_vec())),
        }
        rest = tail.get(length..).ok_or(Malformed)?;
    }
    if rest.is_empty() {
        Ok(Items(items))
    } else {
        Err(Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{hex, vectors};

    #[test]
    fn matches_pyhap_encodings() {
        for case in vectors()["tlv8"].as_array().unwrap() {
            let items: Vec<(u8, Vec<u8>)> = case["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| (item[0].as_u64().unwrap() as u8, hex(&item[1])))
                .collect();
            let borrowed: Vec<(u8, &[u8])> =
                items.iter().map(|(t, v)| (*t, v.as_slice())).collect();
            let encoded = hex(&case["encoded"]);
            assert_eq!(encode(&borrowed), encoded);
            assert_eq!(decode(&encoded).unwrap(), Items(items));
        }
    }

    #[test]
    fn fragments_exact_multiples_of_255() {
        // pyhap's encoder mangles these (it appends the whole value again);
        // the spec, and pyhap's decoder, want two full fragments.
        let value: Vec<u8> = (0..510).map(|i| i as u8).collect();
        let encoded = encode(&[(tag::ENCRYPTED_DATA, &value)]);
        assert_eq!(encoded.len(), 2 * (2 + 255));
        assert_eq!(&encoded[..2], &[0x05, 0xFF]);
        assert_eq!(&encoded[257..259], &[0x05, 0xFF]);
        assert_eq!(
            decode(&encoded).unwrap().get(tag::ENCRYPTED_DATA),
            Some(value.as_slice())
        );
    }

    #[test]
    fn lists_keep_separated_entries_apart() {
        let encoded = encode(&[
            (tag::IDENTIFIER, b"a"),
            (tag::SEPARATOR, b""),
            (tag::IDENTIFIER, b"b"),
        ]);
        assert_eq!(encoded, [1, 1, b'a', 0xFF, 0, 1, 1, b'b']);
        assert_eq!(decode(&encoded).unwrap().0.len(), 3);
    }

    #[test]
    fn rejects_truncated_bodies() {
        assert_eq!(decode(&[6]), Err(Malformed));
        assert_eq!(decode(&[6, 2, 1]), Err(Malformed));
        assert!(decode(&[]).unwrap().0.is_empty());
    }

    #[test]
    fn refusals_match_pyhap() {
        assert_eq!(refusal(2, Refusal::Unavailable), [6, 1, 2, 7, 1, 6]);
        assert_eq!(refusal(4, Refusal::Authentication), [6, 1, 4, 7, 1, 2]);
    }
}
