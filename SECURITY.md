# Security

`lights` is a daemon that runs as root on a Mac, holds the private key of a
HomeKit bridge, and listens on your home network.

## Who wrote it and how it has been checked

The code was written by AI coding agents, and its reviews so far have been done
by AI agents. It has had no independent security audit.

It has been checked in these ways:

- HAP pairing and session frames are tested against pyhap's bytes; Tuya frames,
  the handshake, and the colour and colour-temperature mappings against
  tinytuya and tuya_local; WiZ messages and mapping against pywizlight and Home
  Assistant. The Tuya brightness mapping has no reference vectors.
- The bridge has been run against aiohomekit, a separate HAP controller
  implementation.
- The parsers a peer on the home network can reach are fuzzed: HAP's HTTP,
  pair-setup, pair-verify, the session cipher, a verified controller's
  requests, WiZ datagrams, and Tuya discovery and connections. Several targets
  check properties as well as crashes, for example that no sequence of
  pair-setup messages pairs anyone without the setup code.
- It is in daily use with Apple Home on iPhone, iPad and Mac.
- Constructs that can crash the daemon (`unwrap`, `expect`, `panic!` and slice
  indexing) are denied by clippy outside tests, and the quality gate fails on
  them. `unsafe` is allowed only in the Bonjour FFI module.

The interop run and the fuzzing are started by hand and do not run on every
change. The [interop README](crates/hap-server/tests/interop/README.md) and
[build.md](docs/research/build.md) say how.

## What the daemon exposes on the network

| What | Where | Who can reach it |
|---|---|---|
| HomeKit (HAP) listener | TCP, the port in `home.json`, bound on every IPv4 interface | Only peers with an address on the home network. A connection from anywhere else is closed before a byte is read |
| Bonjour advertisement | `_hap._tcp`, through macOS's own mDNSResponder | Published only on the interface that holds the Mac's home-network address. It carries the bridge's name, port, device id and whether it is paired |
| WiZ socket | UDP 38900, bound on every IPv4 interface | Datagrams from outside the home network are ignored before they are parsed |
| Tuya discovery socket | UDP 6667, bound on every IPv4 interface | Datagrams from outside the home network are dropped before they are decrypted |

The daemon also sends UDP to the WiZ bulbs, opens one TCP connection per Tuya
bulb, and sends a small IGMP report once a minute. It has no HTTP client and
contacts no cloud service. There is no IPv6 listener.

## The home-network-only policy

You name one IPv4 network in `home.json`. Every network-facing part of the
daemon takes traffic only from peers on that network, whatever else the Mac is
connected to, such as a VPN or a second interface. `lights doctor` shows how
many HomeKit connections were refused for this reason.

The Tuya driver applies the check twice: to the sender of a discovery datagram,
and then to the address that the datagram says the bulb has. It connects only
to addresses on the home network.

How much the check is worth depends on the transport. HomeKit runs over TCP,
where a connection cannot complete with a forged source address, so there the
check does keep other networks out. WiZ and Tuya discovery run over UDP, where
the source address of a datagram can be forged. There the check keeps out
traffic from other networks, but a sender that can reach the Mac and lies about
its address gets through.

The check does nothing about devices that are on the home network. HomeKit
pairing is the protection against those.

## How pairing and sessions are protected

The bridge implements the HomeKit Accessory Protocol's own security.
[hap.md](docs/research/hap.md) has the detail.

Pairing is SRP-6a (3072-bit group, SHA-512), keyed by the 8-digit setup code. A
peer that does not know the code cannot pair. After 100 wrong codes, pairing is
refused until the daemon restarts. Once the bridge is paired, pairing with the
code is closed, and further controllers can be added only by an existing admin
controller, over a verified session.

Each connection opens with an X25519 exchange signed with Ed25519 long-term
keys on both sides. Only a controller whose public key is stored verifies.
Before it has verified, a peer can use only the pairing endpoints and, while
the bridge is unpaired, identify. Sessions are encrypted with
ChaCha20-Poly1305, and a frame that fails authentication closes the connection.

The daemon is single-threaded, so a host on the home network could try to lock
out real controllers or stall it. Caps on connections, on unverified
connections, on request sizes, on the time allowed to verify and on pairing
attempts per connection prevent that. Section 5 of hap.md lists them.

The bulbs have their own protocols. A Tuya connection starts with a handshake
that proves both sides hold the bulb's local key. The handshake's three frames
are sealed with AES-128-GCM under the local key, and every later frame under a
per-session key. The WiZ local protocol has no authentication or encryption.

## The boundary between the user and root

The daemon runs as root because macOS drops local-network traffic from a
service that runs as an ordinary user ([ARCHITECTURE.md](ARCHITECTURE.md) has
the observations). Even so, it takes the home, the pairings, the Tuya keys and
the mode from the installing user's state directory.

So anything that runs as that user can do what that user can: control the
lights, change the network the bridge serves, add a controller, read the keys.
The bridge's private key, the setup code and the Tuya keys are plain files
there, readable only by the user.

Such a process should not be able to use the daemon to act as root. These
measures are there to stop it:

- The binary and the launchd plist are root-owned, so the root service never
  executes a file the user can write.
- The log is in a root-owned directory, `/Library/Logs/lights/`, and the file
  itself is readable only by the installing user. launchd opens a daemon's log
  as root and follows a symlink at that path. In a folder the user owns, a
  process running as the user could aim root's writes at any file, and choose
  whole lines of them, because HomeKit names may contain newlines and the
  bridge's name is logged.
- At startup the daemon changes into the state directory and from then on
  works on files relative to it. It refuses to start unless that directory
  belongs to the owner of the installing user's home. Otherwise the user could
  replace the directory, or any folder on its path, with a symlink to a system
  directory, and root would create its files there.
- Files the daemon creates in the state directory are created fresh, never
  through a symlink, and handed to the user. Ownership changes never follow a
  symlink.
- The control socket accepts four requests: status, set a light, doctor,
  restart. Only the user and root can connect to it.

Root is also used for two things on the network side. One is a raw socket for
the IGMP report that keeps Bonjour working. The message is constant and never
leaves the local link. The other is `/usr/sbin/arp`, which restores the Mac's
ARP entry for a bulb it can no longer resolve. The program is run by absolute
path, without a shell, with an empty environment and with arguments built only
from validated addresses. It never replaces a complete entry.

Two risks remain on this boundary.

As root, the daemon follows symlinks when it reads its state files. A process
running as the user can therefore make it read a file the user cannot read,
though what comes back is at most the fragment a parse error quotes. Such a
process can also make the daemon hang, with a FIFO in place of a state file, or
use up memory, with a symlink to `/dev/zero`.

ARP repair takes each light's MAC from `home.json`, so whoever can edit
`home.json` chooses the entry the daemon sets for that light's address.

## How dependencies are vetted

The program holds a private key, so the dependencies of the program that ships
are kept few and checked three ways:

- Every third-party dependency comes from crates.io and is declared once, in
  the root `Cargo.toml`, with the reason it is needed. Adding one needs
  approval. Other registries and git dependencies are refused.
- Cargo is configured to refuse any crate version published less than 7 days
  ago, so a freshly published malicious release gets a week to be noticed
  first.
- An audit runs before every Mac build. The build stops if any RustSec advisory
  applies to a dependency, direct or transitive, including advisories for
  unmaintained, unsound and yanked crates. An advisory can be ignored only by
  id, with a written reason and approval. `deny.toml` lists every advisory
  currently ignored, each with its reason.

The fuzz harness in `fuzz/` is separate. It declares its own dependencies, and
the audit does not cover it.

The cryptographic primitives come from published crates. The protocol code on
top of them, including SRP, is this project's own.

## Remaining risks

- A daemon running as root parses input from the network. The measures above
  reduce that risk without removing it.
- Devices on your home network are not kept out. Any of them can connect to the
  HomeKit port and attempt pairing, within the caps above. While the bridge is
  unpaired, anyone on the home network who knows the setup code can pair.
- WiZ bulbs have no authentication, so any device on the home network can
  control them directly or send the driver forged reports. This is a property
  of the bulbs, with or without `lights`.
- Tuya discovery can be forged. Its key is public, so a device on the home
  network can announce a false address for a bulb, and the driver then tries to
  connect there. Without the bulb's local key the handshake fails, so the
  forger can make a bulb show as offline but cannot control it.
- Whoever holds `hap.json` can impersonate the bridge to your controllers.
- Nothing backs up `hap.json`. Losing it means pairing again and rebuilding
  rooms and scenes. Keep your own copy, stored as a secret.
- A process running as the installing user can make the root daemon read
  through a symlink, hang or use up memory, and whoever can edit `home.json`
  chooses the ARP entry the daemon sets for a light's address. Both are
  described under the user and root boundary above.
