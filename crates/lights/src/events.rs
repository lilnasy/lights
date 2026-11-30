//! Log what changes while the daemon runs: lights coming and going,
//! HomeKit pairings, and the advertised TXT record.

use std::collections::BTreeMap;
use std::time::Duration;

use lights_core::control::LightReport;
use lights_core::hub::Hub;
use lights_hap_server::{Stats, Txt};
use tokio::sync::watch;

use crate::log;

/// How often the daemon looks for changes worth a log line.
const PERIOD: Duration = Duration::from_secs(5);

/// What one light looked like.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    online: bool,
    address: Option<String>,
    note: Option<String>,
}

/// The facts worth logging when they change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    lights: BTreeMap<String, Seen>,
    pairings: Option<usize>,
    txt: Txt,
}

impl Snapshot {
    /// The current facts.
    pub fn take(reports: &[LightReport], stats: &Stats, txt: &Txt) -> Self {
        let lights = reports
            .iter()
            .map(|report| {
                let seen = Seen {
                    online: report.online,
                    address: report.address.clone(),
                    note: report.note.clone(),
                };
                (report.light.clone(), seen)
            })
            .collect();
        Self {
            lights,
            pairings: Some(stats.pairings),
            txt: txt.clone(),
        }
    }
}

/// One `(subsystem, message)` log line per change from `before` to `after`.
pub fn changes(before: &Snapshot, after: &Snapshot) -> Vec<(&'static str, String)> {
    let mut lines: Vec<(&'static str, String)> = after
        .lights
        .iter()
        .filter_map(|(light, seen)| light_change(light, before.lights.get(light), seen))
        .map(|line| ("light", line))
        .collect();
    if let (Some(was), Some(now)) = (before.pairings, after.pairings)
        && was != now
    {
        lines.push(("homekit", format!("pairings now {now} (was {was})")));
    }
    if before.txt != after.txt && !after.txt.is_empty() {
        let record: Vec<String> = after.txt.iter().map(|(k, v)| format!("{k}={v}")).collect();
        lines.push(("bonjour", format!("TXT {}", record.join(" "))));
    }
    lines
}

fn light_change(light: &str, before: Option<&Seen>, now: &Seen) -> Option<String> {
    let came_online =
        now.online && before.is_none_or(|was| !was.online || was.address != now.address);
    let went_offline = !now.online && before.is_none_or(|was| was.online);
    if came_online {
        let address = now.address.as_deref().unwrap_or("unknown address");
        return Some(format!("{light} online at {address}"));
    }
    went_offline.then(|| {
        let note = now.note.as_deref().unwrap_or("no reason given");
        format!("{light} offline: {note}")
    })
}

/// Log changes every few seconds until the daemon exits.
pub async fn watch(hub: &Hub, stats: watch::Receiver<Stats>, txt: watch::Receiver<Txt>) {
    let mut before = Snapshot::default();
    let mut tick = tokio::time::interval(PERIOD);
    loop {
        tick.tick().await;
        let after = Snapshot::take(&hub.reports(), &stats.borrow(), &txt.borrow());
        for (subsystem, message) in changes(&before, &after) {
            log::event(subsystem, message);
        }
        before = after;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(online: bool, address: &str) -> LightReport {
        LightReport {
            light: "desk-lamp".into(),
            name: "Desk Lamp".into(),
            online,
            on: true,
            brightness: 40,
            color: "2700K".into(),
            address: Some(address.into()),
            seen_seconds_ago: Some(1),
            note: (!online).then(|| "no reply".into()),
        }
    }

    fn snapshot(online: bool, address: &str, pairings: usize, txt: &[(&str, &str)]) -> Snapshot {
        let stats = Stats {
            pairings,
            ..Stats::default()
        };
        let txt: Txt = txt
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        Snapshot::take(&[report(online, address)], &stats, &txt)
    }

    #[test]
    fn first_sight_and_transitions_are_logged() {
        let start = snapshot(false, "192.0.2.11", 0, &[]);
        let first = changes(&Snapshot::default(), &start);
        assert_eq!(first, [("light", "desk-lamp offline: no reply".to_owned())]);
        let up = snapshot(true, "192.0.2.11", 1, &[("c#", "8"), ("sf", "0")]);
        assert_eq!(
            changes(&start, &up),
            [
                ("light", "desk-lamp online at 192.0.2.11".to_owned()),
                ("homekit", "pairings now 1 (was 0)".to_owned()),
                ("bonjour", "TXT c#=8 sf=0".to_owned()),
            ]
        );
        let moved = snapshot(true, "192.0.2.12", 1, &[("c#", "8"), ("sf", "0")]);
        assert_eq!(
            changes(&up, &moved),
            [("light", "desk-lamp online at 192.0.2.12".to_owned())]
        );
        assert!(changes(&moved, &moved).is_empty());
    }
}
