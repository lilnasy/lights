//! The WiZ driver's whole pure core fed datagrams from LAN hosts and from
//! outside the LAN, with time passing: routing by MAC and by address,
//! each bulb's tracker and delivery, discovery and registration
//! (`lights_wiz::fuzzing::fleet`). Two bulbs (02:00:00:00:00:01 and :02,
//! 2200-6500 K) on 192.0.2.0/24; nothing is sent.
//!
//! Input: newline-separated lines. The first line's first byte: bit 0 the
//! hub wants both bulbs on, bit 1 in colour rather than white. Every other
//! line is one datagram: byte 0 the sender (192.0.2.<byte>, 0 meaning
//! 198.51.100.1, outside the LAN), byte 1 the time since the previous
//! datagram in units of 100 ms, the rest the datagram.
#![no_main]

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, SystemTime};

use libfuzzer_sys::fuzz_target;
use lights_domain::{
    Brightness, Color, Hue, Kelvin, KelvinRange, Lan, LightState, Mac, Saturation, Wanted,
};
use lights_fuzz::lines;
use lights_wiz::WizBulb;
use lights_wiz::fuzzing::{Datagram, Phone};

fn mac(text: &str) -> Mac {
    text.parse().expect("a valid MAC")
}

fuzz_target!(|data: &[u8]| {
    let lan = Lan::new(Ipv4Addr::new(192, 0, 2, 0), 24).expect("a valid LAN");
    let kelvin = KelvinRange {
        warmest: Kelvin::new(2200).expect("2200 K"),
        coolest: Kelvin::new(6500).expect("6500 K"),
    };
    let bulbs = ["02:00:00:00:00:01", "02:00:00:00:00:02"]
        .map(|text| WizBulb {
            mac: mac(text),
            kelvin,
        })
        .to_vec();
    let phone = Phone {
        mac: mac("02:00:00:00:00:fe"),
        ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 20)),
    };
    let mut lines = lines(data);
    let header = lines
        .next()
        .and_then(|line| line.first().copied())
        .unwrap_or(0);
    let color = if header & 2 == 0 {
        Color::White(Kelvin::new(2700).expect("2700 K"))
    } else {
        Color::Hs {
            hue: Hue::new(120).expect("120 degrees"),
            saturation: Saturation::new(80).expect("80 %"),
        }
    };
    let wanted = (header & 1 != 0).then(|| Wanted {
        state: LightState {
            on: true,
            brightness: Brightness::new(40).expect("40 %"),
            color,
        },
        generation: 1,
        at: SystemTime::now(),
    });
    let mut at = Duration::ZERO;
    let script: Vec<Datagram> = lines
        .map(|line| {
            let [host, step, bytes @ ..] = line else {
                return Datagram {
                    at,
                    from: phone.ip,
                    bytes: line,
                };
            };
            at += Duration::from_millis(100 * u64::from(*step));
            let from = match host {
                0 => Ipv4Addr::new(198, 51, 100, 1),
                _ => Ipv4Addr::new(192, 0, 2, *host),
            };
            Datagram {
                at,
                from: IpAddr::V4(from),
                bytes,
            }
        })
        .collect();
    lights_wiz::fuzzing::fleet(bulbs, lan, phone, wanted, &script);
});
