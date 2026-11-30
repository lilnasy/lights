# Bonjour on macOS from Rust (`lights-bonjour`)

Notes for maintaining `crates/bonjour`: the decisions behind the crate, what was
learned about macOS and home routers, and how to debug discovery.

## Advertising through mDNSResponder

The bridge is advertised by macOS's own mDNSResponder, which the crate reaches
through a thin FFI to `dns_sd` in libSystem. A second mDNS responder would
compete with the system's for UDP 5353 and for the Mac's own records, and would
break Sleep Proxy. That rules out `mdns-sd`, which is a separate responder. The
other existing crates were not used either: `astro-dnssd` and `zeroconf` cannot
update the TXT record after registering, and `zeroconf`'s `bonjour-sys` likely
needs bindgen at build time.

The FFI lives in `ffi/` and is the workspace's only `unsafe` code. `dns_sd`
is part of libSystem, so the FFI links nothing beyond libSystem.

## Registration and recovery

The crate keeps one registration alive: the host record, then the service. Any
error ends it, which withdraws both records, and the crate registers again.

Most errors are retried with backoff, because their causes can clear:
mDNSResponder restarting, a name conflict, Local Network privacy refusing the
process, the Mac having no address on the home network yet. Malformed input (a
parameter, flag or TXT record that mDNSResponder or the encoder rejects) is the
one permanent failure, since retrying cannot help. Input is validated before
the first call, so this fails at startup.

When the pinned address or interface changes, the crate registers again at
once, without backoff.

The service is registered so that macOS does not silently rename it to
"Name (2)" when the name is taken. The clash is reported as an error and
retried like the others. Renaming the bridge is safe, because controllers track
it by the id in the TXT record.

The TXT record comes from the HAP server and is replaced in place whenever it
changes. [hap.md](hap.md) says what its fields mean.

## Host pinning

The Mac's own host name resolves to every address the Mac has, including VPN
interfaces, IPv6 and aliases, and a controller that picks one of those may not
reach the bridge. The service therefore points at a host name of its own,
`bridge.hostname` in `home.json`, which resolves to exactly one address.

That address is the Mac's IPv4 address on the home network. It is IPv4 only
because the HAP listener is. If the Mac has several addresses there, the one
whose netmask matches the home network's prefix is used, which selects the DHCP
lease over, say, a /32 alias.

The host record and the service are registered only on the interface that holds
that address. No interface name is configured. The addresses are checked again
every 30 s, so a new DHCP lease or a move from Wi-Fi to Ethernet is picked up.

## IGMP keepalive

Some Wi-Fi routers and access points forward multicast to a device only while
they remember its IGMP membership, and they can forget it. If the network has no
IGMP querier, nothing asks the Mac to report again, and macOS never reports its
membership on its own.

The Mac then stops receiving mDNS queries, while its own announcements still go
out. iPhones and iPads can no longer find the bridge, so Apple Home on them
shows the lights as "No Response". The Mac itself still controls them. Turning
the Mac's Wi-Fi off and on fixes it until the router forgets again.

So the bridge sends the report itself. The packet is a copy of the kernel's own
IGMPv3 membership report for the mDNS group, 224.0.0.251, captured from
macOS 27. It goes out from the pinned address, at once on a new address or
interface and then every 60 s, with the same IP header as the kernel's:

| Field | Value | Why |
|---|---|---|
| Destination | 224.0.0.22 | All IGMPv3 routers |
| TTL | 1 | It must never leave the link |
| TOS | 0xc0 | Internetwork Control, as the kernel sends |
| IP option | Router Alert | So routers and snooping switches look inside |
| Source | The pinned address | Otherwise the kernel would pick the interface's first address, perhaps an alias |

Sending it needs a raw socket, and so root.

A failed report does not end, block or delay a Bonjour registration. The next
report is due 60 s later whatever the outcome, and only a change, from working
to failing or back, is logged.

This was confirmed on a live Mac: the reports go out every 60 s, and phones
control the lights again.

## Invariants in `ffi/`

Keep these when changing `ffi/`.

- mDNSResponder's replies arrive through C callbacks that write into a heap
  cell whose address never moves. On drop, the connection is closed first and
  the cell freed second, so no callback can reach freed memory.
- dns_sd leaves no connection behind when a call fails, so a failed call must
  not be followed by a deallocation.
- A connection has no thread affinity. dns_sd requires only that calls on one
  connection never overlap, which is why it is `Send` but not `Sync`.
- `DNSServiceRegister` takes the port in network byte order.
- Names and record bytes need only live for the call, because dns_sd copies
  them. A pointer and its length must come from the same buffer.
- The socket belongs to the dns_sd connection and is closed with it. tokio must
  stop watching it while it is still open, which the field order in `Watched`
  guarantees.
- The socket is made non-blocking only after the registration call. It has to
  be non-blocking eventually, because tokio can report a socket readable when
  it is not, and reading replies from a blocking socket would then stall the
  daemon's single thread. It cannot be non-blocking earlier, because setup
  calls read their answer from the same socket and expect it to block.
- `fcntl` is declared variadic, as in C. Apple arm64 passes variadic arguments
  on the stack, so a fixed-argument declaration would pass the flags in the
  wrong place.
- Darwin may shorten the sockaddr of a netmask that `getifaddrs` returns, and
  the bytes past its stated length are uninitialised. Read only the bytes the
  length covers and treat the rest as zero.

## Testing

The pure parts are unit-tested, including TXT encoding against vectors from
python-zeroconf 0.148.0, and the report's checksum.

The FFI and event loop are checked by hand with
`crates/bonjour/examples/advertise.rs`. It advertises a throwaway
`_lightstest._tcp` service, optionally with a pinned host, and changes its TXT
halfway through. It was verified on macOS 27 with `dns-sd -B _lightstest._tcp`,
`dns-sd -L "lights bonjour test" _lightstest._tcp` and
`dns-sd -G v4 <host-name>`. Don't advertise `_hap._tcp` or a real bridge's name
from a test.

Recovery after mDNSResponder restarts is not tested. The unit tests cover how
its errors are classified and the backoff, but not the recovery loop.

## Debugging "Apple Home can't find the bridge"

The [setup guide](../setup.md#9-troubleshooting) covers what an operator can
fix. For a closer look:

1. Read the daemon log, `/Library/Logs/lights/lights.log`, for lines prefixed
   `lights-bonjour:`. A healthy start reports the keepalive first, when the
   registration is opened, and then the registration itself, with the host
   name, address and interface, once mDNSResponder confirms it. A failure
   reports the error and the retry delay.
2. Check the service. `dns-sd -B _hap._tcp` should list the bridge's name
   exactly once. `dns-sd -L "<bridge name>" _hap._tcp` should show
   `<hostname>:<port>` and the TXT record.
3. Check the host name. `dns-sd -G v4 <hostname>` should give the Mac's address
   on the home network, and nothing else.

If the log reports an error code:

- `-65548` means a name is already taken on the network. First make sure the
  old bridge is stopped, since during a takeover it is the likeliest holder.
  The log line does not say which name conflicted. `dns-sd -B _hap._tcp` shows
  whether it is the service name and `dns-sd -G v4 <hostname>` whether it is
  the host name. Change that one in `home.json`, then run `lights restart`.
- `-65570` means Local Network privacy refused the process. The daemon is not
  running as root ([ARCHITECTURE.md](../../ARCHITECTURE.md) explains).
- `-65563` or `-65569` means mDNSResponder restarted. The crate registers again
  by itself.

If the Mac finds the bridge but phones do not, this is the IGMP problem above.
To confirm, turn the Mac's Wi-Fi off and on. If the phones find the bridge
again, the router had dropped the Mac's membership.

If the records are right and Home still fails, the fault is not in Bonjour. See
[hap.md](hap.md).
