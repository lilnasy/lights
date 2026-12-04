# Bonjour on macOS from Rust (`lights-bonjour`)

`crates/bonjour` advertises the bridge as a `_hap._tcp` service so that Apple
Home can find it. The code is small, but several of its choices only make sense
once you know how macOS and home routers behave.

## Advertising through mDNSResponder

macOS already runs an mDNS responder, and the crate asks it to do the
advertising through `dns_sd`, the C API in libSystem. Running a second
responder inside the daemon would mean two processes fighting over UDP 5353 and
over the Mac's own records, and it would break Sleep Proxy. That rules out
`mdns-sd`. The crates that do wrap `dns_sd`, `astro-dnssd` and `zeroconf`,
cannot update a TXT record after registering, which HAP needs.

So the crate has its own thin FFI in `ffi/`. It is the only `unsafe` code in the
workspace, and it links nothing beyond libSystem. Around it, `plan` validates
the input, `endpoint` picks the address, `txt` encodes the TXT record, `status`
sorts mDNSResponder's error codes, `membership` is the IGMP keepalive, and
`mac` is the event loop that ties them together with `backoff`.

## Registration and recovery

There is one registration at a time, made of two `dns_sd` connections, each
with its own socket: the host record first, then the service that points at
it. The crate does not try to repair a registration. Any error drops the whole
thing, which withdraws both records, and it starts again from nothing.

Almost every error is retried, with a delay that doubles from 1 s to 60 s and
resets once a registration is confirmed. The causes tend to clear by
themselves: mDNSResponder restarted, the name is taken, Local Network privacy
refused the process, the Mac has no address on the home network yet.

The exception is a request that can never succeed: a TXT record that does not
encode, or anything mDNSResponder calls malformed. Then `advertise` returns the
error. Only the obvious cases are caught before the first call: an empty name,
a NUL byte, an instance name over 63 bytes, port 0, a bad TXT record. The rest
is left to mDNSResponder, so a malformed service type is rejected only when the
service is registered, after the host record, and a later TXT change that does
not encode ends the run whenever it arrives. The daemon's supervisor starts
`advertise` again each time it returns, so in the log a permanent failure is
the same rejection repeating.

When the Mac's address or interface changes, the crate registers again
immediately, with no delay.

By default mDNSResponder resolves a name clash by quietly renaming the service
to "Name (2)". The crate turns that off (`kDNSServiceFlagsNoAutoRename`), so a
clash is an error like any other and is retried until the name is free.
Renaming the bridge yourself is harmless, because controllers track it by the
id in the TXT record and not by its name.

The TXT record comes from the HAP server over a watch channel and is updated in
place whenever it changes, without registering again. [hap.md](hap.md) explains
its fields.

## Host pinning

A Bonjour service normally points at the Mac's own host name, and that name
resolves to every address the Mac has: VPN interfaces, IPv6, aliases. A
controller that picks the wrong one never reaches the bridge. The service
therefore points at a host name of its own, `bridge.hostname` in `home.json`,
which resolves to exactly one address.

That address is the Mac's IPv4 address on the home network (`bridge.lan`); IPv4
because the HAP listener is IPv4 only. If the Mac has more than one address
there, the one whose netmask matches the network's prefix wins, which picks the
DHCP lease over something like a /32 alias.

Both records are registered only on the interface that holds that address; the
interface follows from the address. The crate looks at the Mac's addresses
again every 30 s, so a new DHCP lease or a move from Wi-Fi to Ethernet is
picked up within that time.

## IGMP keepalive

Some Wi-Fi routers and access points forward multicast to a device only while
they remember its IGMP membership, and after a while they forget it. A network
with an IGMP querier would ask the Mac to report again. Without one nothing
does, and macOS never repeats its report unasked.

The result is a Mac that goes deaf to mDNS queries while its own announcements
still go out. iPhones and iPads can no longer find the bridge, and the Home app
on them shows every light as "No Response", while the Home app on the Mac
itself keeps working. Turning the Mac's Wi-Fi off and on fixes it, until the
router forgets again.

So the bridge sends the report itself: at once on a new address or interface,
then every 60 s. The packet is a byte-for-byte copy of the IGMPv3 membership
report that the macOS 27 kernel sends for the mDNS group, 224.0.0.251, and it
goes out with the same IP header:

| Field | Value | Why |
|---|---|---|
| Destination | 224.0.0.22 | All IGMPv3 routers |
| TTL | 1 | It must never leave the link |
| TOS | 0xc0 | Internetwork Control, as the kernel sends |
| IP option | Router Alert | So routers and snooping switches look inside |
| Source | The pinned address | Left alone, the kernel picks the interface's first address, which may be an alias |

Sending it takes a raw socket, and therefore root.

Reports go out only while a registration is open, and only when the service
has a pinned host, as the bridge's always does. Nothing is sent while the crate
is waiting to retry. In the other direction the two are independent: a report
that fails never ends or delays a registration, and the next one is due 60 s
later either way. The keepalive logs a line when it starts on a new address or
interface, and after that only when reports start failing or start working
again.

## Invariants in `ffi/`

These are the things the `unsafe` code depends on. Each one is easy to break
without noticing.

- mDNSResponder's replies arrive through C callbacks that write into a heap
  cell whose address never moves. On drop, the connection is closed first and
  the cell freed second, so no callback can reach freed memory.
- A failed `DNSServiceCreateConnection` or `DNSServiceRegister` leaves no
  connection behind, so there is nothing to deallocate.
  `DNSServiceRegisterRecord` is different: it fails on a connection that
  already exists, and that connection must still be deallocated, which
  dropping the handle does.
- A connection has no thread affinity. `dns_sd` asks only that calls on one
  connection never overlap, which is why a connection is `Send` but not `Sync`.
- `DNSServiceRegister` takes the port in network byte order.
- `dns_sd` copies names and record bytes, so they only need to live for the
  call. A pointer and its length must come from the same buffer.
- Each socket belongs to its `dns_sd` connection and is closed with it. tokio
  must stop watching it while it is still open; the field order in `Watched`
  is what guarantees that.
- A socket is made non-blocking after its connection's setup calls, which read
  their answer from it and expect it to block, and before tokio watches it.
  tokio can report a socket readable when it is not, and a blocking read would
  then stall the daemon's single thread. Later TXT updates are safe because
  `DNSServiceUpdateRecord` gets its answer on a separate socket.
- `fcntl` is declared variadic, as it is in C. Apple arm64 passes variadic
  arguments on the stack, so a fixed-argument declaration would put the flags
  in the wrong place.
- Darwin may shorten the sockaddr of a netmask that `getifaddrs` returns, and
  the bytes past its stated length are uninitialised. Read only the bytes the
  length covers and treat the rest as zero.

## Testing

The pure parts have unit tests: choosing the address, the backoff, how error
codes are classified, the report's checksum, and TXT encoding against vectors
from python-zeroconf 0.148.0.

The FFI and the event loop can only be checked by hand, with
`crates/bonjour/examples/advertise.rs`. It advertises a throwaway
`_lightstest._tcp` service named "lights bonjour test", changes its TXT record
halfway through and exits. It takes a run time in seconds (20 if you give
none) and, to pin a host, a host name and your home network:

```sh
cargo build -p lights-bonjour --example advertise
sudo target/debug/examples/advertise 60 example-test.local. 192.0.2.0/24
```

Put your own network in place of `192.0.2.0/24`, and run it as root, as the
daemon runs: the keepalive needs its raw socket, and Local Network privacy can
refuse a process that is not root. Watch it from another terminal:

```sh
dns-sd -B _lightstest._tcp
dns-sd -L "lights bonjour test" _lightstest._tcp
dns-sd -G v4 example-test.local.
```

Don't advertise `_hap._tcp` or a real bridge's name from a test.

Nothing tests the recovery loop itself, neither in the unit tests nor in the
example.

## Debugging "Apple Home can't find the bridge"

The [setup guide](../setup.md#9-troubleshooting) covers what someone running
the bridge can fix. When that is not enough, don't rely on `lights doctor`: its
`bonjour` check passes from the moment `advertise` is called and fails only
when it returns, so a registration that is retried forever still passes.

1. Read `/Library/Logs/lights/lights.log` for lines that start with
   `lights-bonjour:`. A healthy start logs the keepalive first, then the
   registration with its host name, address and interface once mDNSResponder
   confirms it. A failure logs the error and how long until the next attempt.
2. Check the service. `dns-sd -B _hap._tcp` should list the bridge's name
   exactly once, and `dns-sd -L "<bridge name>" _hap._tcp` should show
   `<hostname>:<port>` and the TXT record. `<hostname>` is `bridge.hostname`,
   of the form `name.local.`
3. Check the host name. `dns-sd -G v4 <hostname>` should return the Mac's
   address on the home network and nothing else.

What the retried errors in the log mean:

- `-65548`: a name is already taken on the network. During a
  [takeover](hap.md#2-taking-over-a-pairing-from-a-hap-python-bridge) the old
  bridge is the likeliest holder, so make sure it is stopped. The log does not
  say which name clashed; `dns-sd -B _hap._tcp` tells you whether it is the
  service name and `dns-sd -G v4 <hostname>` whether it is the host name.
  Change that one in `home.json` and run `lights restart`.
- `-65570`: Local Network privacy refused the process, which means the daemon
  is not running as root. [ARCHITECTURE.md](../../ARCHITECTURE.md) explains.
- `-65563` or `-65569`: mDNSResponder restarted. The crate registers again by
  itself.
- `no address in <network>/<prefix> yet`: the Mac has no address inside
  `bridge.lan`. Either it is off the network or `bridge.lan` is wrong.
- `mDNSResponder withdrew the registration`: mDNSResponder removed a service
  it had confirmed. The crate registers again.

The permanent failures, `-65540`, `-65543` and `-65549`, leave no
`lights-bonjour:` line. They show up in the supervisor's `bonjour` lines as
`failed: mDNSResponder rejected the request (<code>); restarting in <n>s`, over
and over. Look at the bridge's name, host name and TXT record.

If the Mac finds the bridge and phones do not, suspect the IGMP problem above.
Turn the Mac's Wi-Fi off and on: if the phones find the bridge again, the
router had dropped the Mac's membership. A `could not keep this Mac subscribed`
line in the log means the reports are failing to send.

If the records are right and Home still fails, the fault is not in Bonjour. See
[hap.md](hap.md).
