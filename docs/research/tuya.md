# Tuya local protocol 3.5

`crates/tuya` controls Tuya RGB+CCT bulbs on the local network: commands go
over TCP port 6668, and the bulbs announce themselves on UDP port 6667. It
speaks protocol 3.5 only. Older versions use a different frame (55AA), and
their broadcasts are ignored.

The protocol as described here was learned from tinytuya and tuya_local, and
the code is written against this description. The module docs in
`crates/tuya/src/lib.rs` list the crate's layers.

A bulb accepts exactly one local TCP connection, so while another client such
as Home Assistant's tuya_local holds it, we cannot control the bulb. Each bulb
also has a secret local key, read from `secrets.json`, which must never reach
a log or a `Debug` output. Tests use a dummy key.

## Frame

All integers are big-endian. `n` is the plaintext length.

```
off   len  field
0     4    00 00 66 99        prefix
4     2    00 00              reserved
6     4    seqno
10    4    command
14    4    length = 12 + n + 16   (IV + ciphertext + tag)
18    12   IV                 random per frame
30    n    ciphertext         AES-128-GCM
30+n  16   tag
46+n  4    00 00 99 66        suffix
AAD = bytes 4..18 (reserved, seqno, command, length)
```

Our sequence numbers start at 1 on each connection and count up. The bulb runs
its own counter, so you cannot match a reply to a request by seqno.

On the TCP stream, bytes before a prefix are skipped, so the reader resyncs
after junk. A length field that asks for a body over 4096 bytes is an error
and ends the session; real frames stay under 300.

| Frame | Plaintext |
|---|---|
| From the bulb, over TCP | 4-byte return code (0 = success), then the body |
| A status push from the bulb | Return code, `"3.5"` + 12 zero bytes, JSON |
| A control request from us | `"3.5"` + 12 zero bytes, JSON |
| Every other request from us | Body only |

The driver strips the return code and never looks at it, so a non-zero code
is ignored. A payload that starts with `{` is taken to have no return code,
which discovery broadcasts may do.

Data points can turn up in any frame, so the driver reads them from whatever
the bulb sends and does not care which command carried it. A query reply has
them at `dps`; a push nests them, as `{"protocol":4,"data":{"dps":{...}}}`.

## Session

The first three frames are sealed under the local key and agree a session key.
Everything after that is sealed under the session key.

| Step | Command | Direction | Payload |
|---|---|---|---|
| 1 | 3 | Us to bulb | Our nonce: 16 random bytes |
| 2 | 4 | Bulb to us | Its nonce (16) ‖ HMAC-SHA256(local key, our nonce) (32) |
| 3 | 5 | Us to bulb | HMAC-SHA256(local key, its nonce) |

While waiting for step 2 the driver skips any frame that is not command 4.

To derive the session key, XOR the two nonces, then AES-128-GCM-encrypt those
16 bytes under the local key, with the first 12 bytes of our nonce as IV and
no AAD. The 16 ciphertext bytes are the key; the tag is thrown away.

A wrong local key never reaches the HMAC check. The bulb cannot open our step
1, and what it does then decides what we see. If it answers anyway, its step 2
is sealed under its real key and we fail to open it: "frame failed
authentication (wrong key?)". If it stays silent, the handshake times out,
and the note is the same one a busy bulb gives: "bulb did not complete the
handshake (is another local client connected?)". Nobody has watched a real
bulb with a wrong key, so which of the two it does is unknown; the test covers
only the first.

After the handshake these are the commands in use:

| Command | Name | Payload |
|---|---|---|
| 0x10 | Query | `{}` |
| 0x0d | Control | `{"protocol":5,"t":<unix secs>,"data":{"dps":{...}}}` |
| 0x09 | Heartbeat | `{"gwId":<id>,"devId":<id>}` |
| 0x08 | Status push, from the bulb | Only the data points that changed |

The JSON must be compact, with the fields in the order shown. A bulb ignores
a request that contains spaces.

## Discovery

Every few seconds a bulb broadcasts to UDP 6667 the same 6699 frame described
under [Frame](#frame), as command 0x13, sealed under a broadcast key. The JSON
inside carries the bulb's device id (`gwId`) and current `ip`, and may be
padded with NUL bytes, which the driver trims. That is how the driver finds a
bulb: nobody configures an address, and until the first broadcast arrives the
driver has none and does not try to connect.

The broadcast key is `md5("yGAdlopoPVldABfn")`, a constant shipped in every
Tuya app, so anyone on the network can forge an announcement. The driver
therefore drops a datagram whose sender is outside the home network before
decrypting it, and after decrypting also requires the announced address to be
on the home network. It connects only to addresses that pass both checks.

The socket is bound with SO_REUSEADDR and SO_REUSEPORT, which lets you run a
debug listener or a tinytuya scan next to the driver.

## Data points

These are the data points of an RGBCW light, as tuya_local's `rgbcw_lightbulb`
uses them:

| DP | Name | Values | Mapping |
|---|---|---|---|
| 20 | switch | bool | On/off |
| 21 | work_mode | `white`, `colour`, `scene`, `music` | Which of DPs 22–23 or DP 24 is in force |
| 22 | brightness | 10–1000 | White mode only; percent × 10 |
| 23 | colour temperature | 0–1000 | 0 is the warmest end; linear over the bulb's `kelvin` range in `home.json`, rounded half-to-even |
| 24 | colour_data | 12 lowercase hex chars = three u16 | H in degrees 0–360, S and V 0–1000 (percent × 10) |

Every command that leaves the bulb on carries DP 21, a brightness-only change
included. Switching off sends only DP 20, so the bulb keeps its colour for
next time. In colour mode brightness travels as V inside DP 24, and DP 22 is
not sent.

When reading, only `colour` selects DP 24. Any other value of DP 21, `scene`
and `music` among them, is read like white mode, and so is a bulb that has
not reported DP 21 yet.

DPs 23 and 24 match tuya_local exactly and are tested against its vectors.
DP 22 is our own choice. tuya_local starts from Home Assistant's 0–255
brightness, while the driver is handed a percentage from 1 to 100 and
multiplies it by 10. The result can be up to 2 units away from what tuya_local
would send, and there are no reference vectors for it.

Status pushes carry only what changed, so the driver merges them into a running
picture of the bulb. It has a full light state once it knows DP 20 and either
DP 24 (when DP 21 is `colour`) or DPs 22 and 23.

## Delivery

The hub hands the driver the state Apple Home asked for as a *want*, and the
driver owes the hub an answer for every one: it must *settle* the want, as
confirmed or as abandoned. Until then Apple Home shows the want; afterwards it
shows what the bulb reports. A want is *stale* 30 s after the hub decided it,
and a stale want is never sent, only settled as abandoned. The full contract is
in [ARCHITECTURE.md](../../ARCHITECTURE.md#the-link-contract).

This driver confirms a want only when the bulb reports data points equal to
what was sent. A successful write proves nothing, since a frame written into a
dead socket would leave Apple Home showing a state the bulb never took, and
the bulb's empty acknowledgement of a control request is not proof either.

If no matching report arrives within 10 s, the driver sends one query. If
that does not confirm the want within another 5 s, the want is abandoned.

When the session ends before confirmation, the want counts as unsent and goes
out on the next session, unless it has gone stale by then.

The daemon can start the driver afresh while it keeps running (see
[Debugging](#debugging)). A want that was already current when the new run
started is settled, not replayed.

## Reliability

After a failed or ended session the driver waits before reconnecting: 1 s,
doubling to 30 s. The backoff resets only after a session has stayed up for a
minute. A competing client can let our handshake succeed and then get us
dropped a few seconds later; resetting on every connect would turn that into
a reconnect every second.

A bulb counts as online when a frame from it arrived over the session in the
last 20 s. Broadcasts alone are not enough, or a bulb with a wrong key, or one
that another client holds, would look controllable. But a bulb that answered
in the last minute stays online through a reconnect as long as its broadcasts
keep arriving, so a dropped socket does not flash "No Response" in Apple Home.

When a broadcast shows a new address, the driver ends the session and
reconnects there at once, skipping the backoff.

A session with no frame from the bulb for 25 s is dropped. The driver sends a
heartbeat every 10 s and a full query every 30 s, so a live bulb is never
silent that long.

| Timing | Value | Where |
|---|---|---|
| Heartbeat | 10 s | `health.rs` |
| Periodic query | 30 s | `health.rs` |
| Session dropped after silence | 25 s | `health.rs` |
| Online after a frame | 20 s | `health.rs` |
| Broadcast counts as recent | 15 s | `health.rs` |
| Online through a reconnect | 60 s since the last frame | `health.rs` |
| Reconnect backoff | 1 s, doubling to 30 s | `health.rs` |
| Session resets the backoff | up 60 s | `health.rs` |
| TCP connect, handshake | 5 s each | `connection.rs` |
| Wait for a matching report, then query | 10 s | `delivery.rs` |
| Wait after that query, then abandon | 5 s | `delivery.rs` |
| A want goes stale | 30 s | `WANT_TTL` in `crates/domain` |

## Debugging

Start from the light's note in `lights doctor`. The
[setup guide](../setup.md#9-troubleshooting) covers the fixes that need no
code.

The note holds the last thing that went wrong, and it clears when a session
comes up or a want is confirmed. A session failure is prefixed with the
address that was tried.

| Note | Meaning |
|---|---|
| "waiting for the bulb's discovery broadcast on UDP 6667" | No broadcast has been accepted. The bulb is off, has a different device id, speaks another protocol version, or is outside the home network. |
| "no local key in secrets.json (add it, or run lights import-ha)" | The light has no key, so the driver was not started for it. |
| "frame failed authentication (wrong key?)" | The key in `secrets.json` is probably not the bulb's. |
| "bulb did not complete the handshake (is another local client connected?)" | Another client holds the connection, or the key is wrong and the bulb stayed silent. |
| "bulb closed the connection", "no reply from the bulb for 25 s" | If sessions keep ending this way after a few seconds, another client holds the connection. |
| "no TCP answer within 5 s", "connection failed: …" | The bulb is not reachable at the address it announced. If `arp -an` shows that address as `(incomplete)`, see [ARP repair](../../ARCHITECTURE.md#arp-repair). |
| "abandoned want #N: the bulb never reported it" | A command was sent and the bulb never reported the new state. |
| "abandoned want #N: not delivered within 30 s" | There was no session to send a command on before it went stale. |

Keys are read from `secrets.json` once, when a driver run starts. A run is one
pass of the daemon starting the Tuya driver: it starts a task for every bulb
that has a key, and it ends only on an error from the UDP 6667 socket. A
bulb's TCP errors stay inside that bulb's task. So a key added while a run is
going is not seen until you run `lights restart`. The one exception is the
first key: with no keyed bulb at all the run ends at once and the daemon keeps
retrying, so that key is picked up without a restart.

## Where the tests come from

Frames and the handshake are byte-for-byte equal to tinytuya 1.18.0. The
vectors in `tinytuya_vectors.json` were generated with a dummy key and device
id. The data-point vectors come from tuya_local's own light entity (2026.5.4).
The discovery decoder is tested on a synthetic broadcast, sealed in the real
format under the public key.

The bulb-side frames in the vectors were packed by tinytuya, not captured from
a bulb. Wherever real firmware differs from tinytuya's model, the tests will
not notice.

The discovery datagram and everything a bulb's connection delivers are fuzzed
([build.md](build.md)). Without the local key an attacker gets no further than
frame splitting and failed authentication, but the connection fuzz target
treats the bulb itself as hostile too.
