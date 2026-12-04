# Security

`lights` runs as root on your Mac, holds the private key of a HomeKit bridge,
and listens on your home network. This page says what that exposes, what
protects it, and what you are still trusting if you run it.

## Who wrote it and how it has been checked

The code was written by AI coding agents and has so far been reviewed only by
AI agents. Nobody independent has audited it.

What has been done instead:

- The protocol code is tested against the bytes that established
  implementations produce: pyhap for HomeKit pairing and session frames,
  tinytuya and tuya_local for Tuya, pywizlight and Home Assistant for WiZ.
- The HomeKit server code has been run against aiohomekit, the Python library
  Home Assistant uses to control HomeKit devices. That run uses a test program
  serving one lamp on 127.0.0.1, not the whole daemon. The daemon itself is in
  daily use with Apple Home on iPhone, iPad and Mac.
- Every parser that a device on your network can reach is fuzzed: HomeKit's
  HTTP, pair-setup, pair-verify, the session cipher and a paired controller's
  requests, plus WiZ datagrams and Tuya discovery and connections. Several of
  the fuzz targets check properties as well as crashes, for example that no
  sequence of pair-setup messages pairs anyone who lacks the setup code.
- Code that can crash the daemon (`unwrap`, `expect`, `panic!`, slice
  indexing) is rejected by the linter outside tests. `unsafe` code is denied
  across the workspace, and only the Bonjour crate's `ffi` module opts out. It
  holds the calls into macOS's C interfaces: `dns_sd`, `getifaddrs`,
  `setsockopt` and `fcntl`.

The aiohomekit run and the fuzzing are started by hand, not on every change.
The [interop README](crates/hap-server/tests/interop/README.md) and
[build.md](docs/research/build.md) describe how to run them yourself.

## What it opens on your network

| What | Where | Who can reach it |
|---|---|---|
| HomeKit listener | TCP, the port in `home.json`, on every IPv4 interface | Devices with an address on the home network. A scan from another network sees the port open, because the listener is on every interface, but the connection is closed before a byte is read |
| Bonjour advertisement | `_hap._tcp`, published by macOS's mDNSResponder | Only the interface with the Mac's home-network address. It carries the bridge's name, its host name, that address and the port, and a TXT record with the device id, model, category, config number, setup hash, whether the bridge is paired, and HomeKit's fixed protocol fields |
| WiZ socket | UDP 38900, on every IPv4 interface | Datagrams from outside the home network are ignored before they are parsed |
| Tuya discovery socket | UDP 6667, on every IPv4 interface | Datagrams from outside the home network are dropped before they are decrypted |

Going out, the daemon looks for WiZ bulbs by broadcasting and by sending a
probe to every address in the /24 around the Mac's. It then sends UDP to the
bulbs it found, including a registration that carries the Mac's IP address.
It opens one TCP connection to each Tuya bulb. Once a minute it sends a small
IGMP report, which keeps some routers from dropping the Bonjour queries meant
for the Mac. It has no HTTP client and talks to no cloud service. It does not
listen on IPv6.

## Home network only

You name one IPv4 network in `home.json`, and the daemon answers nothing that
comes from an address outside it, even when the Mac is also on a VPN or a
second interface. The test is the address alone, so another network the Mac
joins that uses the same range, such as a VPN whose pool overlaps, counts as
home. `lights doctor` shows how many HomeKit connections were refused for
this reason. The Tuya driver checks twice: the sender of a discovery
datagram, and then the address the datagram claims for the bulb. It never
connects to an address outside the home network.

How much this is worth depends on the transport. HomeKit runs over TCP, and a
TCP connection cannot complete from a forged source address, so there the
check keeps other networks out. WiZ and Tuya discovery are UDP,
where a sender can lie about its address. Something that can get a packet to
the Mac and claims a home-network address gets past the check.

The check does nothing about devices that are on your home network. Against
those, the protection is HomeKit pairing.

## Pairing and sessions

The bridge implements HomeKit's own security, described in detail in
[hap.md](docs/research/hap.md).

Pairing is SRP-6a (3072-bit group, SHA-512) keyed by the 8-digit setup code,
so a device that does not know the code cannot pair. After 100 wrong codes the
bridge refuses pairing until the daemon restarts. That limit can be used
against you and can be reset: a device on your network can use up the 100
tries and block pairing until a restart, and any program running as you can
restart the daemon through the control socket, which starts the count again.
Once the bridge is paired, the setup code stops working altogether: more
controllers can be added only by an existing admin controller, over its
encrypted session.

A paired controller opens each connection with an X25519 key exchange signed
on both sides with long-term Ed25519 keys, and only a controller whose public
key the bridge has stored gets through. Before a controller has verified, a
connection can reach only the pairing endpoints and, while the bridge is
unpaired, identify. Once it has, the session is encrypted with
ChaCha20-Poly1305, and a frame that fails authentication closes the
connection.

The daemon is single-threaded, so a device on your network could try to stall
it or crowd out the real controllers. There are caps on connections, on
connections that have not yet verified, on request size, on the time allowed
to verify and on pairing attempts per connection. hap.md lists them.

The bulbs bring their own protocols. A Tuya connection opens with a
three-frame handshake that proves both ends hold the bulb's local key. The
handshake is sealed with AES-128-GCM under that key, and everything after it
under a per-session key.
WiZ's local protocol has no authentication and no encryption.

## Your user account and root

The daemon has to run as root: macOS drops local-network traffic from a
service running as an ordinary user ([ARCHITECTURE.md](ARCHITECTURE.md) has
the observations). But everything it acts on, the home, the pairings, the Tuya
keys, the mode, lives in the state directory of the user who installed it. The
bridge's private key, the setup code and the Tuya keys are plain files there,
readable only by that user.

So a program running as you can already do what you can: control the lights,
change which network the bridge serves, add a controller, read the keys. The
daemon does not try to prevent that. What such a program must not be able to
do is use the daemon to become root, and these are the measures against that:

- The binary and the launchd plist are owned by root, so the root service
  never executes a file you can write. `scripts/deploy` refuses to install
  unless `/usr/local`, `/usr/local/libexec` and the binary's own directory
  are real directories that root owns and only root can write to.
- The log lives in a root-owned directory, `/Library/Logs/lights/`, and the
  file itself is readable only by you. launchd opens a daemon's log as root
  and follows a symlink at that path. If the log sat in a folder you own, a
  program running as you could point root's writes at any file on the system.
  `scripts/install` starts a fresh log if the existing one has a second hard
  link, before it makes the log yours.
- At startup the daemon changes into the state directory and from then on
  opens files relative to it. It never creates that directory, and it refuses
  to start unless the directory belongs to the owner of the installing user's
  home. Without this, the directory or any folder on the way to it could be
  swapped for a symlink to a system directory, and root would create its
  files there.
- The daemon makes a file yours only as it creates it. It creates the file
  under a name that must not exist yet, which rules out a symlink or a hard
  link planted there, and changes the owner through the open file, never by
  name. It never changes the owner of a file that already exists. `hap.json`,
  `secrets.json` and the mode file are written this way and then renamed into
  place. An existing `daemon.lock` is used only if it is already yours; one
  that belongs to anyone else, root included, stops the daemon from starting.
- The control socket takes four requests: status, set a light, doctor,
  restart. Only you and root can connect to it. The socket itself sits in
  `/var/run/lights`, a directory only root can change, with a symlink to it
  at `control.sock` in the state directory. Root removes and creates that one
  name there, and changes no owner or mode in the state directory.

Root is used for two more things, both on the network side. One is a raw
socket for the IGMP report that keeps Bonjour working; the message is constant
and never leaves the local link. The other is `/usr/sbin/arp`, which the
daemon runs to restore the Mac's ARP entry for a bulb it can no longer
resolve. It is run by absolute path, without a shell, with an empty
environment and arguments built only from validated addresses, and it never
replaces a complete entry.

Two holes remain here. The daemon, as root, follows symlinks when it *reads*
its state files, so a program running as you can make it read a file you
cannot. What leaks is at most the fragment a parse error quotes. The same
program can hang the daemon by putting a FIFO where a state file should be, or
exhaust its memory with a symlink to `/dev/zero`. And ARP repair takes each
light's MAC address from `home.json`, so whoever can edit `home.json` decides
which ARP entry the daemon sets for that light's address.

## Dependencies

The daemon holds a private key, so it has few dependencies. Each one comes
from crates.io and is declared once, in the root `Cargo.toml`, next to the
reason it is needed; other registries and git dependencies are refused.

Cargo is configured to refuse any crate version published less than 7 days
ago, which gives a malicious release a week to be noticed before it can land
here. `scripts/build-mac`, the script that makes the binary you install,
begins with an audit and stops if a RustSec advisory applies to any
dependency, direct or transitive, including advisories for unmaintained,
unsound and yanked crates. An advisory can be ignored only by id, with a
written reason; `deny.toml` lists the ones currently ignored.

The fuzz harness in `fuzz/` declares its own dependencies and is not covered
by the audit. It is not part of the daemon.

The cryptographic primitives come from published crates. The protocol code
built on them, SRP included, is this project's own.

## What you are still trusting

- A root daemon is parsing input from your network. Everything above lowers
  that risk; none of it removes it.
- Devices on your home network are not kept out. Any of them can connect to
  the HomeKit port and try to pair, within the limits on connections and
  pairing attempts that [hap.md](docs/research/hap.md) lists. While the
  bridge is unpaired, anyone on the network who knows the setup code can
  pair.
- WiZ bulbs have no authentication, so any device on your network can control
  them directly or send the daemon forged reports about them. That is true of
  the bulbs with or without `lights`.
- Tuya discovery can be forged, because its key is public. A device on your
  network can announce a false address for a bulb, and the daemon will try to
  connect there. Without the bulb's local key the handshake fails, so the
  forger can make a bulb show as offline but cannot control it.
- Whoever gets a copy of `hap.json` can impersonate the bridge to your
  controllers. Nothing backs that file up, either, and losing it means pairing
  again and rebuilding your rooms and scenes. Keep a copy, and treat the copy
  as a secret.
- ARP repair pairs a bulb's MAC address, from `home.json`, with the address
  where the bulb was last heard. For a WiZ bulb that is the source address of
  any datagram carrying its MAC, and WiZ datagrams are unauthenticated. So a
  device on your network can choose which address root pins to a bulb's MAC,
  among home-network addresses the Mac has no complete ARP entry for.
- The two holes between your user account and root, described above.
