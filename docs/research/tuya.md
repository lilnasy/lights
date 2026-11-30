# Tuya local protocol 3.5: notes for the `lights-tuya` driver

For whoever maintains `crates/tuya`. What is here was learned from tinytuya and
tuya_local, and it is the specification the code is written against.

The code cites three headings here by name: `§ Frame`, `§ Data points` and
`§ Reliability`. Keep them.

The driver speaks protocol 3.5 only. It controls RGB+CCT ("RGBCW") bulbs over
TCP port 6668 and hears them on UDP port 6667. Older versions use a different
frame (55AA) and are not supported; their broadcasts are ignored.

A Tuya bulb accepts one local TCP connection. While any other local client
holds it, such as Home Assistant's tuya_local, the driver cannot control the
bulb.

The local key is a secret. It comes from `secrets.json`, is never logged, and
is left out of every debug representation. Tests use a dummy key.

The client is our own. `rustuya` claims 3.5 support but was too young to
depend on.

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

Our sequence numbers start at 1 on each connection and count up. The bulb uses
its own counter, so a reply cannot be matched to a request by seqno.

The plaintext layout depends on direction and command:

| Frame | Plaintext |
|---|---|
| Anything from the bulb | 4-byte return code (0 = success), then the body |
| A status push from the bulb | Return code, `"3.5"` + 12 zero bytes, JSON |
| A control request from us | `"3.5"` + 12 zero bytes, JSON |
| Every other request from us | Body only |

Data points can arrive in any frame. They are read from `dps` or `data.dps` of
whatever the bulb sends, whatever its command.

## Session

The first three frames are sealed under the local key. They agree a session
key, under which every later frame is sealed.

| Step | Command | Direction | Payload |
|---|---|---|---|
| 1 | 3 | Us to bulb | Our nonce: 16 random bytes |
| 2 | 4 | Bulb to us | Its nonce (16) ‖ HMAC-SHA256(local key, our nonce) (32) |
| 3 | 5 | Us to bulb | HMAC-SHA256(local key, its nonce) |

To derive the session key, XOR the two nonces, then AES-128-GCM-encrypt those
16 bytes under the local key with the first 12 bytes of our nonce as IV. The 16
ciphertext bytes are the key; the tag is dropped.

With a wrong local key the handshake fails at frame authentication and never
reaches the HMAC check: the bulb's step 2 is sealed under its real key, so
opening it fails first. A handshake that times out usually means another
client holds the bulb's one connection.

After the handshake:

| Command | Name | Payload |
|---|---|---|
| 0x10 | Query | `{}` |
| 0x0d | Control | `{"protocol":5,"t":<unix secs>,"data":{"dps":{...}}}` |
| 0x09 | Heartbeat | `{"gwId":<id>,"devId":<id>}` |
| 0x08 | Status push, from the bulb | Only the data points that changed |

The JSON must be compact, with the fields in the order shown. Bulbs ignore
requests that contain spaces.

## Discovery

Every few seconds the bulb broadcasts an encrypted frame to UDP 6667 that names
its device id (`gwId`) and current `ip`. The driver learns the bulb's address
from it without connecting. No address is ever configured, and until the first
broadcast arrives the driver has none and does not connect.

The broadcast key is public: `md5("yGAdlopoPVldABfn")`, a constant in every
Tuya app. Anyone on the network can therefore forge an announcement, so the
driver admits one in two steps. It drops a datagram whose sender is outside the
home network without decrypting it. For the rest, it decrypts the payload and
also requires the announced address to be on the home network. It connects only
to addresses admitted this way.

The port is bound with SO_REUSEADDR and SO_REUSEPORT, so a debug listener or a
tinytuya scan can run next to the driver.

Tuya broadcasts generally reach the Mac even on networks where the Mac's own
broadcasts do not reach the bulbs (the WiZ case, [wiz.md](wiz.md)).

## Data points

The data points of an RGBCW light, as tuya_local's `rgbcw_lightbulb` uses them:

| DP | Name | Values | Mapping |
|---|---|---|---|
| 20 | switch | bool | On/off |
| 21 | work_mode | `white`, `colour`, `scene`, `music` | Sent with every colour or white change; `scene` and `music` are read like white mode |
| 22 | brightness | 10–1000 | White mode only; percent × 10 |
| 23 | colour temperature | 0–1000 | Linear over the bulb's configured white range, rounded half-to-even |
| 24 | colour_data | 12 hex chars = three u16 | H 0–360, S 0–1000, V 0–1000 |

DPs 23 and 24 match tuya_local exactly and are vector-tested. DP 22 as
percent × 10 is up to 2 units off tuya_local's mapping and has no reference
vectors.

Switching off sends only DP 20, so the bulb keeps its colour. A colour change
carries brightness as V in DP 24 and does not send DP 22.

Status pushes are partial, so reports are merged into a running picture. A
light state exists once DP 20 is known, together with DP 24 when DP 21 is
`colour`, or otherwise with DPs 22 and 23.

## Delivery

The hub's contract with a driver is in
[ARCHITECTURE.md](../../ARCHITECTURE.md): every want must end up settled, as
confirmed or abandoned.

This driver confirms a want only when the bulb reports data points equal to
what was sent. A successful write is not enough, because a frame written into a
dead socket would leave Apple Home showing a state the bulb never took. The
bulb's empty acknowledgement of a control request is not enough either.

A want that stays unconfirmed is followed by one query. If that does not
confirm it, the want is abandoned and Apple Home falls back to what the bulb
really reports.

If the session ends before confirmation, the want counts as unsent and goes out
on the next session if it is still fresh. A restarted driver settles the
current want instead of replaying it.

## Reliability

The reconnect backoff resets only after a session that stayed up a minute. A
competing client that holds the single connection can let our handshake succeed
and then have us dropped seconds later, and resetting on every connect would
turn that into a reconnect storm.

A bulb is online when it has answered over the session recently. Broadcasts
alone do not make it online; otherwise a bulb with a wrong key, or one whose
connection another client holds, would look controllable. Broadcasts do keep a
bulb that answered recently online through a reconnect, so a dropped socket
does not flash "No Response" in Apple Home.

A broadcast showing a new address ends the session, and the driver reconnects
there at once, skipping any backoff.

A silent session is dropped. The driver sends heartbeats and periodic queries,
so a live bulb is never silent for long.

The reason for the last failure is published as the light's note, which
`lights doctor` shows. It is cleared when a session comes up.

## Debugging

The [setup guide](../setup.md#9-troubleshooting) covers what an operator can
fix. Start from the light's note in `lights doctor`:

- No address yet: no admitted broadcast has arrived. The bulb is off, has a
  different device id, speaks another protocol version, or is outside the home
  network.
- Authentication fails: the key in `secrets.json` is not the bulb's.
- The handshake times out, or sessions drop after seconds: another client
  holds the connection.
- No TCP answer: the bulb is not reachable at the address it announced. If
  `arp -an` shows that address as `(incomplete)`, see ARP repair in
  ARCHITECTURE.md.

A key added to `secrets.json` is not picked up until the daemon is restarted.
Keys are read when a driver run starts, and a run with at least one keyed bulb
lasts until a socket error. Only when no Tuya light has a key does the driver
retry by itself.

## Provenance and risks

Frames and the handshake are byte-for-byte equal to tinytuya 1.18.0. The
vectors file was generated with a dummy key and device id, and records how. The
data-point vectors come from tuya_local's own light entity (2026.5.4). The
discovery decoder is tested on a synthetic broadcast: fictional ids and
documentation-range addresses, sealed in the real format under the public key.

Fuzzing covers the discovery datagram and what a bulb's connection delivers;
see [build.md](build.md). Without the local key an attacker reaches only frame
splitting and failed authentication, but the connection target also treats the
bulb itself as hostile.

The bulb-side frames in the vectors were packed by tinytuya, not captured from
a bulb. Anything real firmware does differently from tinytuya's model is
untested.
