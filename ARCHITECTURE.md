# lights: architecture

`lights` is a single Rust binary for an Apple Silicon Mac. Started as
`lights serve` it is a daemon that shows your WiZ and Tuya bulbs in Apple Home
as one HomeKit bridge with a light per bulb. Every other subcommand is a
command-line tool, most of which talk to that daemon.

If you want to install or run it, the [setup guide](docs/setup.md) is the
place. The rules for changing the code are in [AGENTS.md](AGENTS.md).

## The pieces

```
Apple Home (iPhone, iPad, Mac, home hub)
      | HAP: HTTP over TCP, IPv4, port from home.json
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

The workspace is eight crates. Each depends only on crates above it in this
table.

| Crate | Path | What it owns | Depends on |
|---|---|---|---|
| `lights-domain` | `crates/domain` | The vocabulary everything else shares: light state whose ranges are enforced when a value is built, colour maths that matches Home Assistant's numerically, `Mac`, `Lan` (the home network), and the hub/driver link | |
| `lights-hap-pairing` | `crates/hap-pairing` | The bridge's identity, stored pairings, pair-setup, pair-verify and the session cipher. It does no I/O on the network: bytes in, bytes out | |
| `lights-wiz` | `crates/wiz` | The WiZ UDP protocol and its driver | domain |
| `lights-tuya` | `crates/tuya` | The Tuya 3.5 protocol and its driver | domain |
| `lights-bonjour` | `crates/bonjour` | Advertising the bridge through macOS's mDNSResponder. Its `ffi` module holds the only `unsafe` code in the workspace. Off macOS it logs and waits | domain |
| `lights-hap-server` | `crates/hap-server` | HAP's dialect of HTTP, connections, accessories, characteristics and events | domain, hap-pairing |
| `lights-core` | `crates/core` | The home as loaded and validated from `home.json`, the hub, the mapping between lights and HomeKit, and the protocol the CLI speaks to the daemon | domain, hap-server |
| `lights` | `crates/lights` | The binary: the CLI, the daemon's wiring and supervision, the control socket, modes, `doctor`, secrets, file ownership, ARP repair and the Home Assistant import | all of them |

The drivers know nothing about HomeKit, and the `hap-*` crates know nothing
about lights. `lights-core` is the only place the two meet. A HomeKit concept
in a driver, or a bulb concept in the HAP server, is a sign the change belongs
in core.

What one crate may rely on in another is listed in a `PUBLIC CONTRACT` block
in the module's header: `lib.rs` in most crates, and `home.rs`, `hub.rs` and
`homekit.rs` in core. Treat anything outside those blocks as private to its
crate. `lights-domain` is the exception. It has no such block because every
crate uses all of it, and it is owned by the orchestrator, as AGENTS.md
explains.

The protocol crates each have a research note that records how the protocol
actually behaves and where that knowledge came from:
[hap.md](docs/research/hap.md) for both `hap-*` crates,
[wiz.md](docs/research/wiz.md), [tuya.md](docs/research/tuya.md) and
[bonjour.md](docs/research/bonjour.md). The build, the scripts, the dependency
audit and fuzzing are in [build.md](docs/research/build.md).

## From the Home app to a bulb and back

When you tap a light in the Home app, your phone (HAP calls it a controller)
sends a write for a characteristic, such as On or Brightness, over its
encrypted connection to `lights-hap-server`. The server knows nothing about
bulbs; it hands the write to a `Backend`, which is `lights-core::homekit`.
That turns the characteristic value into a change to a light and gives it to
the hub.

The hub is the single owner of every light's state. It folds the change into
the full state it wants for that light and publishes that as a `Wanted` on the
light's link. The light's driver picks it up, talks to the bulb, and publishes
an `Observation` back on the same link: whether the bulb answers, the state it
reports, and where it is on the network. When an observation changes the
state the hub shows for a light, the hub tells the HAP server, which sends an
event to every subscribed controller except the one whose write caused it.

A change made with `lights set` takes the same path from the hub onwards, and
so does a change nobody asked the bridge for: someone uses the WiZ app, the
driver observes it, and the Home app updates.

Drivers report; they never decide. If you find yourself wanting a driver to
remember what a light "should" be, that logic belongs in the hub. A write to a
bulb that is not answering is refused by the hub, which is what the Home app
shows as "No Response".

The daemon runs all of this on one thread, as tokio tasks. Six subsystems
(hub, WiZ, Tuya, HomeKit, Bonjour, control socket) each run under a supervisor
in `crates/lights/src/supervise.rs`: when one returns an error, the supervisor
logs it and starts that subsystem again with backoff. ARP repair and the task
that logs changes are not supervised. A panic is not caught by anything. The
release build aborts on panic, so the whole daemon exits and launchd starts it
again, which is one more reason the code returns errors and never panics.

### The link contract

Each light has exactly one link, defined in `crates/domain/src/link.rs`. Both
directions are "latest value wins" channels, so the hub never blocks on a slow
bulb and a driver only ever sees the newest want.

A want carries the full state, a generation number that only goes up, and the
time the hub decided it. An observation carries, along with the bulb's state,
the newest generation the driver has *settled*. Settled means finished with:
either the bulb confirmed the state, or the driver gave up on it. Until a want
is settled the hub keeps showing the want instead of what the bulb reports.
Once it is settled the hub believes the bulb again, even if the bulb did not
change.

An old command must never undo what someone has since done by hand. Two rules
make sure of it.

- A want is *stale* once more than 30 s have passed since the hub decided it
  (`Wanted::is_fresh`), and a driver never sends a stale want. If a bulb was
  switched off at the wall and comes back a minute later, the "off" from
  before must not replay. The driver still has to settle a stale want, as
  abandoned, or the hub would go on showing it.
- A restarted driver does not replay the current want. The daemon keeps each
  link's original driver end and gives every driver run a `fork()` of it,
  which sees only wants published after the restart.

Every want must therefore end up settled, one way or the other. As a backstop,
if a driver never settles one, the hub stops waiting after 60 s and believes
the bulb.

## Where state lives

Nothing about a particular home is compiled in. It all lives in the state
directory: `~/Library/Application Support/lights/` of the user who installed
the bridge, or `$LIGHTS_HOME` if that is set. The directory is mode 0700. The
daemon never creates it; `lights init`, `import-ha` and `mode` do, running as
you.

| File | Holds | Written by |
|---|---|---|
| `home.json` | The bridge and each light. The [setup guide](docs/setup.md) documents the fields; unknown keys are refused | You |
| `hap.json` | The bridge's identity, the pairings, and `c#` | `lights init` or `lights import-ha`, then the HAP server |
| `secrets.json` | Tuya local keys, by device id | `lights import-ha`, or you |
| `mode` | `standby`, `drivers` or `bridge` | `lights mode <m>` |
| `control.sock` | The CLI's socket to the daemon. Under a root daemon it is a symlink to a socket in `/var/run/lights`, owned by the user and mode 0600; otherwise it is the socket itself | The daemon |
| `daemon.lock` | A lock that allows one daemon per state directory | The daemon |

The CLI is the same binary as the daemon. `status`, `set`, `doctor` and
`restart` go to the daemon over `control.sock`. `init`, `import-ha` and
`pairing-code` read and write the state files themselves and need no daemon.
`mode` and `help` work either way: `mode` restarts the daemon if there is one,
and `help` lists the lights, asking the daemon first and reading `home.json`
if none answers. `wiz-probe <ip>` asks one WiZ bulb for its state on a socket
of its own, without the daemon or the state files.

## Modes

The `mode` file decides how much of the daemon runs. `lights mode <m>` writes
it and asks the daemon to exit, and launchd starts it again in the new mode.

| Mode | Runs |
|---|---|
| `standby` | The control socket only |
| `drivers` | Also the hub, the WiZ driver and ARP repair. No Tuya, no HomeKit, no Bonjour |
| `bridge` | Everything |

Modes exist for taking over from another bridge that already holds the
pairing, such as Home Assistant's. Two bridges with the same identity on the
network at once would fight over that pairing, so the takeover happens in
steps: `drivers` proves the daemon can reach the bulbs while the old bridge is
still serving HomeKit, and `bridge` is the cutover. `drivers` leaves Tuya out
because a Tuya bulb accepts only one local connection and the old system may
still be holding it.

The daemon falls back to `standby` whenever it is unsure: when the `mode` file
is missing or unreadable, and when `home.json` is unusable, whatever the mode
says. In the second case it stays up so that `lights doctor` can report the
error, where otherwise launchd would keep restarting a daemon that cannot
start. `scripts/install` never installs in `bridge` mode either. Going on the
network as a bridge is always a deliberate `lights mode bridge`.

## What you must not break

Most of the code can be reshaped freely. These few things cannot.

**AIDs and IIDs are permanent.** Apple Home remembers each light, and its
room, name and scenes, by the accessory id and instance ids declared in
`home.json`. Once a home is paired those numbers never change, and nothing in
the code may renumber them. The configuration number `c#`, which tells
controllers to fetch the accessory list again, is a separate thing and does
change.

**The bridge's identity exists in one file.** The device id, the private key
and the pairings are only in `hap.json`. Nothing backs it up, and losing or
regenerating it means pairing with Apple Home again from scratch. Be careful
with any code path that writes that file.

**One bridge per identity on the network.** Controllers track a bridge by its
device id, and two with the same id would fight over the pairing. This is what
modes are for, and why nothing should start advertising as a side effect.

**Bulbs are found by MAC or device id, never by a configured IP.** WiZ bulbs
are matched by MAC and Tuya bulbs by device id, because routers hand out new
addresses when bulbs rejoin. `home.json` has no IP field for a light and
should not grow one.

**Secrets stay out of logs, git and tests.** That means the bridge's private
key and the Tuya local keys. Assume both the repository and the logs can be
read by anyone.

**The bridge answers the home network only.** `home.json` names one IPv4
network as `bridge.lan`, and every part that listens or sends checks its peers
against it, whatever else the Mac happens to be connected to.
[SECURITY.md](SECURITY.md) states the policy and what it protects.

## On the Mac

| What | Where |
|---|---|
| Service | LaunchDaemon `local.lights`, `/Library/LaunchDaemons/local.lights.plist`, running as root with `HOME` set to the installing user's home |
| Binary | `/usr/local/libexec/lights/lights`, owned by root |
| Log | `/Library/Logs/lights/lights.log`, readable by the installing user |
| State | The installing user's state directory |

The daemon is root but its state belongs to the user. Every file it creates
in the state directory, `hap.json` included, is created fresh and given to the
directory's owner through the new file's own descriptor, before anything else
can reach it. It never changes the owner of a file that already exists.
[SECURITY.md](SECURITY.md) describes the boundary between the two.

### Why the daemon runs as root

macOS Local Network privacy (Apple's TN3179) decides which processes may reach
hosts on the local network, and a LaunchDaemon with `UserName` set does not
get that permission. Nothing fails visibly: sends report success and no reply
ever arrives. Sending UDP on the LAN and registering Bonjour services both
need the permission; accepting inbound TCP does not. TN3179 exempts processes
running as root, so the daemon is a root LaunchDaemon.

The same thing will bite you while developing. A binary started from a
terminal or from a coding agent's shell is blocked in the same silent way, so
`lights wiz-probe` can time out against a bulb that is perfectly fine. Apple's
own `nc` is not blocked; use it when you need to probe a bulb by hand.

### Code that looks unnecessary and is not

Some parts of the daemon exist only because of how macOS and home routers
behave on a real network. Each looks like something you could delete.

Host pinning and the IGMP keepalive, in `lights-bonjour`, keep the bridge
findable by phones; [bonjour.md](docs/research/bonjour.md) explains them. The
unicast sweep in WiZ discovery finds bulbs on networks that do not pass
broadcasts through to them; that is in [wiz.md](docs/research/wiz.md). ARP
repair has no research note, so it is described here.

### ARP repair

After the Mac's ARP cache is flushed, for example when Wi-Fi restarts, macOS
can fail to resolve some 2.4 GHz bulbs again. `arp -an` shows them as
`(incomplete)`, and every send to them fails with "Host is down" until someone
sets an entry by hand.

`crates/lights/src/neighbours.rs` does that by itself. For a light that is
offline but was heard in the last 5 minutes at an address on the home network,
it reads the Mac's ARP entry for that address, and if there is none, or it
never resolved, it sets a temporary entry using the light's MAC from
`home.json`.

Five minutes is short enough that DHCP will not have given the address to
another device. The entry is temporary so that it expires like a learned one
and the bulb takes over as soon as it answers for itself. An entry that already
resolves is left alone, even when it names a different MAC; the daemon logs
that and does nothing.

Changing the ARP table needs root, so the repair runs only when the daemon is
root, and only in the modes that run the hub: `drivers` and `bridge`, not
`standby`.

One consequence reaches into `home.json`: every light's `mac` has to be right,
Tuya lights included, even though a Tuya bulb is found by its device id.
