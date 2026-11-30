//! `arp -n <ip>`'s answer on macOS, read into an [`Entry`].
//!
//! macOS prints one line per entry and drops leading zeros in each octet:
//!
//! ```text
//! ? (192.0.2.68) at (incomplete) on en1 ifscope [ethernet]
//! ? (192.0.2.70) at 2:0:0:0:0:1 on en1 ifscope [ethernet]
//! 192.0.2.9 (192.0.2.9) -- no entry
//! ```

use std::net::Ipv4Addr;

use lights_domain::Mac;

/// This Mac's hardware-address entry for one IPv4 address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// There is none.
    Absent,
    /// The Mac asked who has the address and never heard back.
    Incomplete,
    /// The address resolves to this hardware address.
    Complete(Mac),
}

/// The entry for `ip` in `arp -n <ip>`'s output. `None` when the output is
/// empty, has a line that is not about `ip` in a known form, or names
/// different entries (one per interface) that disagree.
pub fn parse(output: &str, ip: Ipv4Addr) -> Option<Entry> {
    let mut entries = output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line_entry(line, ip));
    let first = entries.next()??;
    entries.all(|entry| entry == Some(first)).then_some(first)
}

/// One line: `<host> (<ip>) at <hardware> ...` or `<host> (<ip>) -- no entry`.
fn line_entry(line: &str, ip: Ipv4Addr) -> Option<Entry> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let [_host, named, rest @ ..] = tokens.as_slice() else {
        return None;
    };
    if *named != format!("({ip})") {
        return None;
    }
    match rest {
        ["at", "(incomplete)", ..] => Some(Entry::Incomplete),
        ["at", hardware, ..] => mac(hardware).map(Entry::Complete),
        ["--", "no", "entry", ..] => Some(Entry::Absent),
        _ => None,
    }
}

/// `2:0:0:0:0:1`: exactly six octets of one or two hex digits.
fn mac(text: &str) -> Option<Mac> {
    let mut bytes = [0u8; 6];
    let mut octets = text.split(':');
    for byte in &mut bytes {
        *byte = octet(octets.next()?)?;
    }
    octets.next().is_none().then_some(Mac::from_bytes(bytes))
}

/// One or two hex digits and nothing else (`from_str_radix` alone would
/// also take a sign).
fn octet(text: &str) -> Option<u8> {
    let digits = (1..=2).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit());
    digits.then(|| u8::from_str_radix(text, 16).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 70);

    fn entry(output: &str) -> Option<Entry> {
        parse(output, IP)
    }

    fn mac(text: &str) -> Mac {
        text.parse().unwrap()
    }

    /// Provenance: the line shapes `/usr/sbin/arp -n <ip>` and `arp -an`
    /// print on the target Mac (macOS 27.2.1), read as a normal user (no
    /// change to the table), with addresses replaced by documentation
    /// values. Single-digit octets appear there: leading zeros are dropped.
    #[test]
    fn reads_the_forms_macos_prints() {
        assert_eq!(
            entry("? (192.0.2.70) at (incomplete) on en1 ifscope [ethernet]\n"),
            Some(Entry::Incomplete)
        );
        assert_eq!(
            entry("? (192.0.2.70) at 2:0:0:0:0:1 on en1 ifscope [ethernet]\n"),
            Some(Entry::Complete(mac("02:00:00:00:00:01")))
        );
        assert_eq!(
            entry("192.0.2.70 (192.0.2.70) -- no entry\n"),
            Some(Entry::Absent)
        );
    }

    /// Synthetic variations on the observed shapes: two-digit octets, the
    /// `permanent` flag (seen on the Mac) and `no entry on <interface>`.
    #[test]
    fn reads_full_octets_and_extra_flags() {
        assert_eq!(
            entry("? (192.0.2.70) at 2:a0:ff:c:0:10 on en1 ifscope permanent [ethernet]"),
            Some(Entry::Complete(mac("02:a0:ff:0c:00:10")))
        );
        assert_eq!(
            entry("192.0.2.70 (192.0.2.70) -- no entry on en1"),
            Some(Entry::Absent)
        );
    }

    #[test]
    fn agreeing_lines_count_once_and_disagreeing_ones_are_unknown() {
        let twice = "? (192.0.2.70) at 2:0:0:0:0:1 on en0 ifscope [ethernet]\n\
                     ? (192.0.2.70) at 2:0:0:0:0:1 on en1 ifscope [ethernet]\n";
        assert_eq!(
            entry(twice),
            Some(Entry::Complete(mac("02:00:00:00:00:01")))
        );
        let split = "? (192.0.2.70) at (incomplete) on en0 ifscope [ethernet]\n\
                     ? (192.0.2.70) at 2:0:0:0:0:1 on en1 ifscope [ethernet]\n";
        assert_eq!(entry(split), None);
    }

    #[test]
    fn anything_else_is_unknown() {
        for output in [
            "",
            "\n",
            "arp: 192.0.2.70: Unknown host",
            "? (192.0.2.71) at 2:0:0:0:0:1 on en1 ifscope [ethernet]",
            "? (192.0.2.7) at (incomplete) on en1 ifscope [ethernet]",
            "? (192.0.2.70) at 2:0:0:0:1 on en1 ifscope [ethernet]",
            "? (192.0.2.70) at 2:0:0:0:0:1:5 on en1 ifscope [ethernet]",
            "? (192.0.2.70) at 2:0:0:0:0:123 on en1 ifscope [ethernet]",
            "? (192.0.2.70) at 2:0:0:0:0:+1 on en1 ifscope [ethernet]",
            "? (192.0.2.70) at 2:0:0:0::1 on en1 ifscope [ethernet]",
            "? (192.0.2.70) at",
            "? (192.0.2.70) is somewhere",
            "? (192.0.2.70) at (incomplete) on en1 ifscope [ethernet]\nsomething else",
        ] {
            assert_eq!(entry(output), None, "{output:?}");
        }
    }
}
