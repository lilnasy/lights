# lights: architecture

`lights` is one Rust binary for macOS on Apple Silicon. Run as `lights serve`,
it is a daemon that presents WiZ and Tuya bulbs to Apple Home as one HomeKit
bridge. Every other subcommand is the CLI.

To install or run the project, follow the [setup guide](docs/setup.md). The
rules for changing code are in [AGENTS.md](AGENTS.md).

## Terms

| Term | Meaning |
|---|---|
| HAP | HomeKit Accessory Protocol, here over IP: HTTP on a TCP connection, encrypted once a controller has proved who it is |
| Controller | An Apple device that controls accessories: an iPhone, iPad, Mac or home hub |
| Bridge, accessory | The bridge is one HAP server that presents several accessories. Each light is an accessory |
| AID, IID | Accessory id, and instance id of a service or characteristic within an accessory. Apple Home files its rooms, names and scenes under these numbers |
| Characteristic | One readable or writable value of an accessory, such as On or Brightness |
| Pairing | A controller's long-term key, stored by the bridge. Pair-setup creates the first pairing from the setup code; pair-verify opens each later connection |
| Bonjour, TXT record | How controllers find the bridge on the network (mDNS). The TXT record carries the bridge's id, whether it is paired, and `c#` |
| `c#` | The configuration number. Controllers fetch the accessory list again only when it changes |
| Home network | The one IPv4 network named in `home.json` as `bridge.lan` |
| State directory | `~/Library/Application Support/lights/` of the installing user, or `$LIGHTS_HOME` |
| Want, observation | What the hub wants a light to be, and what the light's driver reports about it |
| Operator | Whoever installs and runs the bridge |

## What runs

```
Apple Home controllers
      | HAP over TCP, IPv4, port from home.json
      v
lights-hap-server --pairing--> lights-hap-pairing --> hap.json
      | Backend (trait)          ^ Notification (events)
      v                          |
lights-core::homekit ------> lights-core::hub <------ control.sock <-- lights CLI
                               |          ^
                        Wanted |          | Observation     (one link per light)
                               v          |
              lights-wiz (one task)      lights-tuya
              UDP, one socket            TCP, one connection per bulb;
              for every bulb             bulb address from its UDP broadcasts

lights-hap-server --TXT record--> lights-bonjour --> macOS mDNSResponder
```

A HomeKit write changes the hub's wanted state for a light, and the hub
publishes the new want on that light's link. The driver's observations come
back on the same link, and the hub turns real changes into HomeKit events. An
event is not sent to the connection whose write caused it.

The daemon is single-threaded tokio. Each subsystem runs under a supervisor
that logs a failure and restarts the subsystem with backoff, so no failure is
fatal to the daemon.

The CLI talks to the daemon over a Unix socket for `status`, `set`, `doctor`
and `restart`. `init`, `import-ha` and `pairing-code` work on the state files
directly and need no daemon. `mode` and `help` work without a daemon and use
one if it is running, `mode` to restart it and `help` to list its lights.

## Crates (dependency order)

| Crate | Path | Owns | Workspace deps | Research note |
|---|---|---|---|---|
| `lights-domain` | `crates/domain` | Light state with ranges enforced by construction; colour maths that matches Home Assistant's numerically; `Mac`; `Lan`, the home network; the hub/driver link | none | |
| `lights-hap-pairing` | `crates/hap-pairing` | Bridge identity, stored pairings, pair-setup, pair-verify, the session cipher. It has no transport of its own: it takes bytes and returns bytes | none | [hap.md](docs/research/hap.md) |
| `lights-wiz` | `crates/wiz` | The WiZ UDP protocol and driver | domain | [wiz.md](docs/research/wiz.md) |
| `lights-tuya` | `crates/tuya` | The Tuya 3.5 protocol and driver | domain | [tuya.md](docs/research/tuya.md) |
| `lights-bonjour` | `crates/bonjour` | Advertising through macOS's mDNSResponder. Its `ffi` module is the only `unsafe` code in the workspace. Off macOS it logs and waits | domain | [bonjour.md](docs/research/bonjour.md) |
| `lights-hap-server` | `crates/hap-server` | HAP's HTTP dialect, connections, accessories, characteristics, events | domain, hap-pairing | [hap.md](docs/research/hap.md) |
| `lights-core` | `crates/core` | The home (loaded and validated from `home.json`), the hub, the mapping between lights and HomeKit, the CLI/daemon protocol | domain, hap-server | |
| `lights` | `crates/lights` | The binary: CLI, daemon wiring and supervision, control socket, modes, doctor, secrets, file ownership, ARP repair, Home Assistant import | all | |

Nothing in the drivers refers to HomeKit, and nothing in the `hap-*` crates
refers to lights. `lights-core` is the only crate that maps between the two.

A `PUBLIC CONTRACT` block in a module header lists what other crates may rely
on. It is in `lib.rs` in most crates, and in `home.rs`, `hub.rs` and
`homekit.rs` in core.

The build, the scripts, the audit and fuzzing are described in
[build.md](docs/research/build.md).

## Invariants

| # | Invariant | Reason |
|---|---|---|
| 1 | Once Apple Home has paired, the AIDs and IIDs declared in `home.json` never change | Apple Home files rooms, names and scenes under them |
| 2 | The bridge identity (device id, private key, pairings) is never lost. It exists only in `hap.json` | Losing it means pairing Apple Home again. Nothing backs it up |
| 3 | Only one bridge with a given identity advertises at a time | Controllers track the bridge by device id; two would fight over the pairing |
| 4 | Drivers find bulbs by MAC (WiZ) or device id (Tuya), never by a configured IP | Routers hand out new addresses when bulbs rejoin |
| 5 | The hub is the only owner of light state; drivers report and never decide | One place resolves "wanted" against "observed" |
| 6 | Secrets (the bridge's private key, Tuya local keys) never appear in logs, git or tests | The repository and logs are treated as readable by anyone |
| 7 | The link contract below | A stale or replayed command would undo what someone did by hand |
| 8 | Every network-facing part takes traffic only from peers on the home network | The bridge must answer the home network only, whatever else the Mac is connected to. [SECURITY.md](SECURITY.md) states the policy |

### The link contract

Each light has one link between the hub and its driver
(`crates/domain/src/link.rs`).

The hub publishes a want: the full state, a generation number that only rises,
and the time it decided. The driver publishes an observation: whether the bulb
answers, its state, its address, a note for `lights doctor`, and the newest
generation it has settled. A want is settled when the bulb has confirmed it or
the driver has given up on it.

A want older than 30 s is not delivered. If someone switches a bulb off at the
wall and on again a minute later, an old command must not replay. The driver
still settles the want, as abandoned, so that the hub stops showing it. For the
same reason, a restarted driver does not replay the current want.

Until a want is settled, the hub shows the want in place of the bulb's report.
If a driver never settles a want, the hub gives up waiting after 60 s and
believes the bulb.

## State

Nothing about a particular home is compiled in. Everything lives in the state
directory, which is mode 0700 and owned by the user.

| File | Holds | Written by |
|---|---|---|
| `home.json` | The bridge and each light. The [setup guide](docs/setup.md) has the fields and their rules; unknown keys are refused | The operator |
| `hap.json` | Bridge identity, pairings, `c#` | `lights init` or `lights import-ha`, then the HAP server |
| `secrets.json` | Tuya local keys, by device id | `lights import-ha`, or the operator |
| `mode` | `standby`, `drivers` or `bridge` | `lights mode <m>` |
| `control.sock` | The CLI's socket to the daemon | Daemon |
| `daemon.lock` | Exclusive lock: one daemon per state directory | Daemon |

## Modes

`lights mode <m>` writes the `mode` file and asks the daemon to exit. launchd
restarts it in the new mode.

| Mode | Runs |
|---|---|
| `standby` | Control socket only |
| `drivers` | Adds the hub, the WiZ driver and ARP repair. No Tuya, no HomeKit, no Bonjour |
| `bridge` | Everything |

The modes exist so that a takeover from another bridge can be done in steps
without ever putting two bridges on the network (invariant 3). `drivers` is the
step that proves network access before the takeover. It omits Tuya because a
Tuya bulb accepts one local connection, which the old system may still hold.

A missing or unusable `mode` file means `standby`. So does an unusable
`home.json`, whatever the mode, so that `lights doctor` can report the error
instead of launchd restarting a daemon that cannot start. `scripts/install`
refuses `bridge` mode, so installing cannot put a bridge on the network by
accident.

## On the Mac

| What | Where |
|---|---|
| Service | LaunchDaemon `local.lights`, `/Library/LaunchDaemons/local.lights.plist`, running as root with `HOME` set to the installing user's home |
| Binary | `/usr/local/libexec/lights/lights`, root-owned. The CLI is the same binary, run as the user |
| Log | `/Library/Logs/lights/lights.log`, readable by the installing user |
| State | The installing user's state directory |

The daemon is root, but its state belongs to the user. Files it creates in the
state directory are handed to the directory's owner. [SECURITY.md](SECURITY.md)
describes the boundary between the two.

### Why the daemon runs as root

macOS Local Network privacy (Apple TN3179) decides which processes may reach
hosts on the local network. On macOS 27, a LaunchDaemon with `UserName` set,
and binaries started from a terminal or a coding agent's shell, had their LAN
traffic silently dropped: sends reported success and nothing came back. Sending
LAN UDP and registering Bonjour services needed the permission, and accepting
inbound TCP did not. TN3179 exempts processes that run as root, so the daemon
is a root LaunchDaemon.

The same block affects anyone working on the code. `lights wiz-probe` run from
a shell can time out although the bulb is fine. Apple's own `nc` is not
blocked, so use it for a probe by hand.

### What macOS and home routers made necessary

Three parts of the daemon exist only because of behaviour seen on a real
network, and can look unnecessary to someone who has not seen it.

- Host pinning and the IGMP keepalive keep the bridge findable by phones. See
  [bonjour.md](docs/research/bonjour.md).
- The unicast sweep in WiZ discovery finds bulbs on networks that do not pass
  broadcasts to them. See [wiz.md](docs/research/wiz.md).
- ARP repair (`crates/lights/src/neighbours.rs`) has no research note, so it is
  described below.

### ARP repair

After the Mac's ARP cache is flushed, for example by a Wi-Fi restart, macOS can
fail to resolve some 2.4 GHz bulbs again. `arp -an` shows them as
`(incomplete)`, and sends fail with "Host is down" until an entry is set by
hand.

The daemon sets that entry itself. For a light that is offline and was heard
in the last 5 minutes at an address on the home network, it reads the Mac's ARP
entry for that address. If there is none, or it never resolved, it sets a
temporary entry for the light's MAC from `home.json`.

The 5 minutes are short enough that DHCP has not yet given the address to
another device. The entry is temporary so that it expires like a learned one,
and a bulb that later answers for itself takes over. A complete entry is left
alone: if the address resolves to a different MAC, the daemon logs that and
does nothing. Changing the ARP table needs root, so the repair works only when
the daemon runs as root.

Every light's `mac` in `home.json` must therefore be right, Tuya lights
included, although a Tuya bulb is found by device id.
