# HomeKit Accessory Protocol (IP): notes for this bridge

For maintainers of `crates/hap-pairing` (identity, pairings, the pairing
exchanges, the session cipher) and `crates/hap-server` (HTTP, accessories,
characteristics, events).

Behaviour follows HAP-python (pyhap) 5.0.0, the library behind Home Assistant's
HomeKit Bridge; `file.py` names in code comments point there.

Other documents cite the section numbers, so keep them.

## 1. What a controller holds you to

A controller remembers the bridge by the values below, and stays paired only
while the bridge goes on serving the same ones.

| What | Why it matters |
|---|---|
| The bridge's long-term key | Signs every pair-verify. A new key is a new bridge |
| The device id | Controllers track the bridge by it, in the TXT record and inside pair-verify |
| Each controller's id and public key | The id is stored and returned exactly as the controller sent it |
| AIDs and IIDs | Apple Home files rooms, names and scenes under them |

A stored controller id must keep its spelling. iOS 16+ unpairs when
list-pairings returns its id in lowercase. Ids are compared as UUIDs, ignoring
case, but what is stored and listed is what the controller sent.

Renaming the bridge is safe, because controllers track the device id.

`hap.json` holds the pairing. Losing it means pairing again and rebuilding
rooms and scenes.

Controllers remember `c#` from the TXT record and fetch the accessory list
again only when it changes. The server raises it by itself at startup whenever
the accessory list differs from the last one it served.

What HAP means by each field of the TXT record:

| Field | Meaning |
|---|---|
| `c#` | Configuration number; see above |
| `id` | The device id |
| `sf` | Status flags. 1 means unpaired and accepting pair-setup; 0 means paired. This bridge keeps it at 1 after the 100-code lockout, although pair-setup is then refused |
| `md` | Model name. This bridge sends `bridge.name` there, as pyhap does |
| `ci` | Category; 2 is a bridge |
| `pv` | Protocol version |
| `s#` | State number |
| `ff` | Feature flags |
| `sh` | Setup hash, which lets a controller match a setup payload (the QR code or setup URI) to this accessory. It plays no part when someone types the 8-digit code |

## 2. Taking over a pairing from a HAP-python bridge

A bridge that serves the values in section 1 inherits the pairing, so nobody
pairs again and Home keeps its rooms and scenes. `lights import-ha` does this
from copies of two Home Assistant files; the [setup guide](../setup.md) has the
steps.

The import reads pyhap's state file as follows:

| pyhap state | Becomes | Note |
|---|---|---|
| `mac` | The device id | |
| `private_key`, `public_key` | The bridge's key | Import refuses a pair that do not match |
| `paired_clients` (UUID → key) | Each controller's public key | |
| `client_uuid_to_bytes` | Each controller's id, as the controller sent it | If absent, the UUID in uppercase, which is what Apple sends |
| `client_properties[uuid].permissions` | Admin or not | Bit 0. An older file without the table makes everyone admin |
| `config_version` | `c#` | |
| Setup code, setup id | Not imported | Home Assistant makes new ones on every start, so `lights` makes its own |

The accessory layout is not in that file. It is declared in `home.json` and
must equal what the old bridge served:

- The bridge is AID 1. Each light keeps its old AID.
- In each light, the information service is IID 1 and its characteristics run
  to IID 7, or to 8 if the accessory had a hardware revision.
- The light service follows at 8 (or 9), then On, Brightness, Hue, Saturation
  and ColorTemperature at the next five IIDs.

That is the numbering Home Assistant assigns, and loading refuses any other.

Stop the old bridge before starting this one, since only one may serve the
identity.

`c#` must end up above whatever the old bridge last advertised, because a
controller that sees a `c#` it already knows keeps its old accessory list. The
import raises the copied number by one on first start. If the old bridge kept
running after the copy was taken, its number may have advanced further; then
raise `config_number` in `hap.json` before the first start.

## 3. Cryptography

The algorithms are HAP's: SRP-6a (3072-bit group, SHA-512) for pair-setup,
X25519 with Ed25519 signatures for pair-verify, HKDF-SHA-512 for every derived
key, and ChaCha20-Poly1305 for pairing messages and session frames. The
primitives come from published crates; SRP is our own, on a constant-time
big-integer crate.

SRP's byte conventions follow pyhap's `hsrp.py`, the reference this bridge is
tested against. `k` and `u` hash values padded to 384 bytes. `B` is sent and
hashed without leading zeros. `A` is hashed as received. `K = H(S)` hashes `S`
without leading zeros. There is one deliberate difference from pyhap: `K` is
always the full 64-byte digest, where pyhap drops a leading zero byte.

Degenerate values are refused: `A ≡ 0 (mod N)` and `u = 0` in pair-setup, and
an all-zero shared secret in pair-verify (a low-order controller key).

The first controller to finish pair-setup becomes an admin. Once the bridge is
paired, pair-setup is refused.

Session frames carry at most 1024 bytes each, with a counter per direction as
the nonce. A frame that fails authentication closes the connection without an
answer.

## 4. HTTP behaviour Home relies on

- Pair-setup and pair-verify are open to anyone. Identify is open only while
  the bridge is unpaired. Everything else needs a verified connection, and
  `/pairings` needs an admin. Until a connection is verified, those endpoints
  answer HTTP 470.
- A fully successful write answers 204 with no body. Otherwise the answer is
  207 with a status on every entry. Reads do the same, with 200 in place of
  204. An unreachable bulb is status -70402, which Home shows as "No Response";
  an unknown id is -70409.
- Subscriptions belong to a connection and die with it. Home sends them again
  after every pair-verify.
- Events use their own status line, `EVENT/1.0 200 OK`. They go only to
  verified, subscribed connections, and never to the connection whose write
  caused the event.
- For a timed write, `PUT /prepare` reserves an id for a short time. A write
  that carries an id without a live reservation fails entirely.
- Pair-verify's last response goes out in plaintext, and encryption starts
  with the next byte in both directions. Anything already received past the
  verifying request must be decoded again as frames.
- Removing the last admin removes every pairing. The bridge becomes unpaired
  and the removed controllers' connections close, but only after the response
  has been written, so Home never sees the change before its answer.

## 5. Hardening

Only peers on the home network get past accept; [SECURITY.md](../../SECURITY.md)
states that policy. A connection from elsewhere is closed unread and takes no
slot.

Any host on the home network can still connect, and the daemon has one thread.
Each limit below exists to stop such a host locking out real controllers or
stalling the daemon. The values are constants in the code.

| Limit | Stops |
|---|---|
| A cap on unverified connections (16); a newcomer evicts the oldest | Idle hosts filling every slot |
| A deadline to pair-verify after connecting (30 s) | The same, by holding slots open |
| A cap on all connections (64); at the cap a newcomer evicts the oldest unverified one, or is refused if all are verified | Connection floods. HAP requires room for at least 8 controllers |
| A socket write timeout | Peers that stop reading |
| Caps on a request's head, header count and body, and on undecoded bytes held | Unbounded buffering |
| One request answered per turn of the loop, then a yield | Pipelined key exchanges monopolising the one thread |
| A budget of pair-setup and pair-verify requests per connection | The same |
| One pair-setup at a time, server-wide | Parallel SRP exchanges, each a costly computation |
| Pair-setup locks after 100 wrong codes, until restart | Guessing the 8-digit code |
| A cap on stored pairings (16, the least HAP asks for) | A pairing table without bound |
| A pairing change is applied to a copy and kept only if saving succeeded | Acknowledging a pairing that a restart would lose |
| TCP keepalive | Vanished controllers holding slots for hours; HAP has no keepalive of its own |

## 6. Verification

- TLV8, SRP values, pair-setup and pair-verify transcripts, `/pairings`
  sequences and session frames equal pyhap 5.0.0's byte for byte, from a
  throwaway identity and fixed randomness.
- `/accessories` is byte-identical to a reference body in pyhap's shape and
  key order.
- aiohomekit 3.2.20 identifies, pairs, verifies, reads, writes, receives
  events, lists pairings and unpairs against a test server. It is run by hand;
  steps are in `crates/hap-server/tests/interop/README.md`.
- Seven fuzz targets cover this code; see [build.md](build.md). Two go through
  a `fuzzing` module in `hap-server`. The five pairing targets call
  `hap-pairing`'s public API directly, with the harness playing the controller.
- Apple controllers have pair-verified against an imported pairing, and again
  after the bridge was renamed. The bridge is in daily use with Apple Home on
  iPhone, iPad and Mac.

## 7. Known compatibility quirks

- `B` and `S` are hashed without leading zeros, as pyhap does (section 3), and
  each starts with a zero byte about once in 256 exchanges. A controller that
  pads where this code does not would fail that pair-setup with an
  authentication error; a retry uses fresh values. Pair-verify does not use
  SRP, so an existing pairing is unaffected.
- There is no event coalescing window. Only notifications already queued are
  merged, so a burst of changes can produce several events.
- When `/accessories` cannot read a live value it serves a placeholder, the
  format's default clamped to the minimum. Home sees the real status when it
  reads the value itself.

## 8. Debugging

| Symptom | Where to look |
|---|---|
| Home cannot find the bridge at all | This is a discovery problem; see [bonjour.md](bonjour.md) |
| Home finds the bridge but will not pair | The `sf` field: a paired bridge refuses pair-setup. After 100 wrong codes pair-setup locks until the daemon restarts. A second pair-setup while one is running is told the bridge is busy |
| After a takeover, Home shows old, wrong or missing lights | `c#` is not above what the old bridge advertised, or the old bridge is still running (section 2) |
| A controller on iOS 16 or later removes its pairing | The spelling of its stored id changed (section 1) |
| Home finds the bridge but shows "No Response" for everything | Pair-verify is failing: the controller is not in `hap.json`, or the bridge is unpaired. In `lights doctor`, `homekit-txt` shows `sf=1` when unpaired, and `store` and `homekit-listener` show how many pairings and verified connections there are. The server itself logs nothing about pair-verify |
| A test client gets HTTP 470 | It skipped pair-verify, as a script can in the interop run. Apple Home never does |
| A connection hangs right after pair-verify | The switch from plaintext to frames (section 4) |
| An event never arrives | Subscriptions are per connection, and the writer's own connection is skipped (section 4) |
| One light shows "No Response" | Its driver reports the bulb unreachable. See `lights doctor` and the driver's note |
| A controller cannot connect at all | `lights doctor` counts connections refused for coming from outside the home network |

To reproduce a protocol problem away from Apple Home, use the interop run in
section 6, which drives every step from a script and logs what the server saw.
