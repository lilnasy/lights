//! Controller pairing identifiers.
//!
//! Apple sends a 36-byte uppercase UUID string. pyhap (and so Home
//! Assistant's state) keys pairings by the parsed UUID, so two spellings of
//! the same UUID name the same controller; anything else must match exactly.

/// Whether `stored` and `sent` identify the same controller.
pub(crate) fn same_controller(stored: &str, sent: &str) -> bool {
    stored == sent || uuid(stored).is_some_and(|id| uuid(sent) == Some(id))
}

/// The UUID in `text`, parsed as Python's `uuid.UUID(text)` does: optional
/// `urn:`/`uuid:` prefix and braces, hyphens anywhere, 32 hex digits.
fn uuid(text: &str) -> Option<u128> {
    let text = text.replace("urn:", "").replace("uuid:", "");
    let digits: String = text
        .trim_matches(|c| c == '{' || c == '}')
        .chars()
        .filter(|c| *c != '-')
        .collect();
    if digits.len() != 32 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(&digits, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPLE: &str = "C7A0E5B2-4F1D-4E8A-9B3C-2D6F8E1A5B7C";

    #[test]
    fn uuid_spellings_match() {
        assert!(same_controller(APPLE, APPLE));
        assert!(same_controller(
            APPLE,
            "c7a0e5b2-4f1d-4e8a-9b3c-2d6f8e1a5b7c"
        ));
        assert!(same_controller(APPLE, "{C7A0E5B24F1D4E8A9B3C2D6F8E1A5B7C}"));
        assert!(!same_controller(
            APPLE,
            "C7A0E5B2-4F1D-4E8A-9B3C-2D6F8E1A5B7D"
        ));
    }

    #[test]
    fn other_identifiers_match_exactly() {
        assert!(same_controller("controller-1", "controller-1"));
        assert!(!same_controller("controller-1", "Controller-1"));
        assert!(!same_controller("", APPLE));
    }
}
