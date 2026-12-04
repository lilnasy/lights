# HomeKit Accessory Protocol notes

What `crates/hap-pairing` and `crates/hap-server` rely on that you would not
guess from the code alone.

Where HAP leaves room, the bridge copies an existing accessory implementation
rather than inventing behaviour. Mostly that is HAP-python (pyhap) 5.0.0, the
library behind Home Assistant's HomeKit Bridge. In three places it is
HAP-NodeJS: HTTP 470 on an unverified connection, refusing identify once
paired, and the placeholder value in `/accessories`. You can tell which one a
code comment means: a `file.py` name is a file in pyhap, and HAP-NodeJS is
always named.

If HAP is new to you, the outline is short. A controller (an iPhone, iPad or
Mac running Home) pairs once, using the 8-digit code: that exchange is
*pair-setup*, and it ends with each side holding the other's long-term public
key. Every connection after that opens with *pair-verify*, where both sides
prove they hold those keys and agree on session keys. From then on the
connection is HTTP inside encrypted frames. Accessories are numbered by AID,
and the services and characteristics inside each one by IID.

The messages of both exchanges are numbered. Pair-setup is M1 to M6: M1/M2
start SRP, M3/M4 trade proofs that both sides know the code, and M5/M6
exchange the long-term keys. Pair-verify is M1 to M4. Odd numbers come from
the controller, even ones from the bridge. Each message body is TLV8, a list
of tag, length, value items in which a value longer than 255 bytes is split
across consecutive items with the same tag.

## 1. What a controller remembers

A controller has no notion of "the bridge at this address". It knows a handful
of values, and it stays paired only for as long as the bridge keeps serving
exactly those:

| Value | What depends on it |
|---|---|
| The bridge's long-term key | It signs every pair-verify. A new key is a new bridge |
| The device id | How controllers recognise the bridge, both in the TXT record and inside pair-verify |
| Each controller's id and public key | Pair-verify checks them, and list-pairings returns them |
| AIDs and IIDs | Home attaches rooms, names and scenes to them |

The first three live in `hap.json`. Lose the file and you pair again and
rebuild your rooms and scenes. The bridge's name is not on the list, so
renaming it is safe.

The controller's id needs care. iOS 16 and later unpair when list-pairings
returns their id in a different case from the one they sent, so the id is
stored and returned byte for byte. Matching is looser, and there are two
rules: `hap-pairing` treats two ids as the same controller when they are the
same UUID, however it is spelled, while `hap-server` compares the strings
ignoring ASCII case when it looks up a verified controller's rights or closes
its connections.

Controllers also cache the accessory list. They remember `c#` from the TXT
record and fetch the list again only when the number they see differs from
the one they remember. You don't manage it by hand: at startup the server
hashes the accessory list, and if the hash differs from the one in `hap.json`
it moves `c#` on by one. After 65535 the number wraps to 1, as HAP requires.

The TXT record's fields:

| Field | Meaning |
|---|---|
| `c#` | Configuration number, as above |
| `id` | The device id |
| `sf` | Status flags. 1 is unpaired and accepting pair-setup, 0 is paired. It stays 1 after the 100-code lockout (section 5), even though pair-setup is then refused |
| `md` | Model name. The bridge sends `bridge.name` here, as pyhap does |
| `ci` | Category; 2 is a bridge |
| `pv` | Protocol version |
| `s#` | State number |
| `ff` | Feature flags |
| `sh` | Setup hash. It lets a controller match a QR code or setup URI to this accessory, and is not used when someone types the 8-digit code |

## 2. Taking over a pairing from a HAP-python bridge

A bridge that serves another bridge's values is that bridge as far as Home
can tell. That is how `lights import-ha` replaces a Home Assistant HomeKit
Bridge without anyone pairing again or losing a room. The
[setup guide](../setup.md) has the steps; this is what happens underneath.

The import reads pyhap's state file:

| pyhap state | Becomes | Note |
|---|---|---|
| `mac` | The device id | |
| `private_key`, `public_key` | The bridge's key | Refused if the two don't match |
| `paired_clients` (UUID → key) | Each controller's public key | |
| `client_uuid_to_bytes` | Each controller's id, as the controller sent it | If absent, the UUID in uppercase, which is what Apple sends |
| `client_properties[uuid].permissions` | Admin or not | Bit 0. An older file without this table makes everyone an admin |
| `config_version` | `c#` | Copied unchanged |
| Setup code, setup id | Nothing | Home Assistant makes new ones on every start, so `lights` makes its own |

The state file says nothing about accessories. Those are declared in
`home.json`, and the numbering has to come out the same as the old bridge's:

- The bridge is AID 1. Its protocol information service is IID 8, and the
  version characteristic in it is IID 9.
- Each light keeps the AID it had.
- Inside a light, the information service is IID 1 and its characteristics run
  to IID 7, or to 8 if the accessory had a hardware revision.
- The light service comes next, at 8 or 9, followed by On, Brightness, Hue,
  Saturation and ColorTemperature on the five IIDs after it.

This is how Home Assistant numbers things, and `lights` refuses to load
anything else.

Two things can still go wrong. The old bridge must be stopped before this one
starts, because only one bridge may serve an identity. And the first `c#` this
bridge advertises must differ from the last one the old bridge advertised, or
controllers keep the accessory list they have cached. One more than the old
number is the simple choice, and it is what you get by default: an imported
store has no hash yet, so the server adds one to the copied number the first
time it starts. That is enough unless the old bridge went on running after the
copy was taken and moved its own number on in the meantime. In that case set
`config_number` in `hap.json` to the old bridge's latest number, or anything
above it, before the first start.

## 3. Cryptography

The algorithms are the ones HAP specifies: SRP-6a over the 3072-bit group with
SHA-512 for pair-setup, X25519 with Ed25519 signatures for pair-verify,
HKDF-SHA-512 for every derived key, and ChaCha20-Poly1305 for pairing messages
and session frames. The primitives come from published crates. SRP is written
here, on top of a constant-time big-integer crate.

SRP's letters, as the code and its comments use them: `N` is the group's
modulus, `A` and `B` are the controller's and the bridge's public values, `u`
is a hash of both, `k` is a constant hashed from the group, `S` is the secret
both sides compute and `K` is the session key hashed from it.

SRP implementations differ in how they pad and encode values before hashing.
This one follows pyhap's `hsrp.py`:

- `k` and `u` hash their inputs padded to 384 bytes.
- `B` is sent and hashed without leading zeros.
- `A` is hashed exactly as received.
- `K = H(S)` hashes `S` without leading zeros.

There is one deliberate difference. `K` is always the full 64-byte digest;
pyhap drops a leading zero byte from it.

Pair-setup refuses an `A` that is zero or not below `N`, and refuses `u = 0`.
Pair-verify refuses an all-zero shared secret, which is what a low-order
controller key produces.

The first controller to finish pair-setup becomes an admin, and from then on
pair-setup is refused. Further controllers are added by an admin through
`/pairings`.

When a pairing request is refused, the reply carries one of these codes. It is
the first thing to look at when pairing fails:

| Code | Sent when |
|---|---|
| Unknown (1) | The request is malformed or out of order, an added controller's id is already stored with a different key, or saving `hap.json` failed |
| Authentication (2) | Wrong setup code, a bad signature, a controller that is not paired, pair-verify against an unpaired bridge, or `/pairings` from a controller that is not an admin |
| MaxPeers (4) | Adding a pairing when 16 are stored |
| MaxTries (5) | Pair-setup after 100 wrong codes |
| Unavailable (6) | Pair-setup when the bridge is already paired |
| Busy (7) | Pair-setup while another connection holds it (section 5) |

A session frame is a 2-byte little-endian length, the ciphertext and a 16-byte
tag. The length counts the plaintext, is at most 1024, and is also the frame's
additional authenticated data. The nonce is a counter kept separately for each
direction. A frame that fails authentication closes the connection with no
reply.

## 4. HTTP behaviour Home relies on

**Who may call what.** Pair-setup and pair-verify are open to anyone. Identify
works only while the bridge is unpaired; after that it answers 400 with status
-70401. Everything else needs a verified connection and answers HTTP 470
without one, and `/pairings` also needs an admin.

**The switch to encryption.** Pair-verify's last response goes out in
plaintext, and encryption starts with the very next byte in both directions.
A controller may already have sent its first encrypted request by the time the
server gets there, so anything received after the verifying request has to be
decoded again as frames.

**Status codes.** A write that succeeds completely answers 204 with no body.
If any part fails, the answer is 207 with a status on every entry, including
the ones that worked. Reads follow the same rule with 200 in place of 204. An
unreachable bulb is status -70402, which Home shows as "No Response". An
unknown id is -70409.

**Events.** They have their own status line, `EVENT/1.0 200 OK`, and go only
to verified connections that subscribed. The connection whose write caused the
change does not get one. Subscriptions belong to the connection and die with
it; Home sends them again after every pair-verify.

**Timed writes.** `PUT /prepare` reserves an id for as long as the controller
asks, up to 60 s, and a connection can hold 16 reservations. A write that
carries an id with no live reservation writes nothing: the answer is 207 with
-70410 on every value. An `ev` subscription in the same request still takes
effect.

**Removing pairings.** Removing the last admin removes every pairing: the
bridge becomes unpaired and the removed controllers' connections close. The
response is written first, so Home always gets its answer before the
connection goes away.

**Saving pairings.** A pairing change is made on a copy of the store and kept
only if `hap.json` was saved. If saving fails the controller gets the Unknown
error, so the bridge never acknowledges a pairing that a restart would lose.

## 5. Limits on connections and requests

Only peers on the home network get past accept. A connection from anywhere
else is closed without being read and does not count against any limit below.
[SECURITY.md](../../SECURITY.md) explains that policy.

That still leaves every device on the home network able to connect, and the
daemon has a single thread. The limits here keep one such device, whether
hostile or just broken, from locking out real controllers or stalling the
daemon. Files are in `crates/hap-server/src/` unless the path says otherwise.

| Limit | Defined in | What it stops |
|---|---|---|
| 16 unverified connections; a newcomer evicts the oldest | `registry.rs` | Idle hosts using up every connection |
| 30 s from accept to a finished pair-verify | `connection.rs` | A host that connects and then holds the connection open without verifying |
| 64 connections in all. At the cap a newcomer evicts the oldest unverified one, or is refused if all are verified | `registry.rs` | Connection floods. HAP requires room for at least 8 controllers |
| 10 s for a socket write | `connection.rs` | Peers that stop reading |
| A request head of 8 KiB, 32 headers, a body of 64 KiB | `http.rs` | A request that never ends being buffered without bound |
| 64 KiB of received bytes not yet decoded as frames | `transport.rs` | The same, on an encrypted connection |
| One request answered per turn of the loop, then a yield | `connection.rs` | A peer pipelining key exchanges to monopolise the thread |
| 8 pair-setup and pair-verify requests per connection in 60 s; one more closes it | `subscriptions.rs` | One connection repeating key exchanges to keep the thread busy |
| One pair-setup at a time across the whole server | `server.rs` | Parallel SRP exchanges, each of them expensive |
| Pair-setup locks after 100 wrong codes, until restart | `crates/hap-pairing/src/setup.rs` | Guessing the 8-digit code |
| 16 stored pairings, the minimum HAP requires | `crates/hap-pairing/src/pairings.rs` | A pairing table that grows without bound |
| 16 timed-write reservations per connection, each at most 60 s | `subscriptions.rs` | Reservations piling up |
| A connection 1024 notifications behind skips them; 64 at most go into one event | `registry.rs`, `connection.rs` | A slow connection making the server hold events for it |
| TCP keepalive: probes after 60 s idle, every 15 s, 4 unanswered | `server.rs` | Vanished controllers holding connections for hours. HAP has no keepalive of its own |

The single pair-setup deserves a closer look, because it can lock out a real
controller for a while. A connection takes the claim with its first pair-setup
request and keeps it until the pairing is saved or the connection closes. A
connection that sent M1 and went quiet, or failed and stayed open, therefore
blocks everyone else with Busy until it goes away, which is at the latest when
its 30 s deadline to verify runs out.

## 6. Checking a change

`hap-pairing`'s unit tests compare it with pyhap 5.0.0 byte for byte: TLV8,
SRP values, whole pair-setup and pair-verify transcripts, `/pairings`
sequences and session frames. The vectors are in
`crates/hap-pairing/testdata/pyhap.json`. No generator for them is committed.
To add some, run pyhap 5.0.0 with a throwaway identity and fixed randomness,
and write what you ran into the file's `provenance`.

`hap-server`'s tests run the real server with a fake pairer and unencrypted
frames. They compare `/accessories` with a reference body in pyhap's shape and
key order.

So no automated test puts the real handshake and cipher behind the real
server. The only check of the two crates together is an interop run against a
separate controller implementation, aiohomekit 3.2.20. It identifies, pairs,
verifies, reads, writes, receives events, lists pairings and unpairs against a
test server. You run it by hand after touching pairing, framing, HTTP or the
JSON shapes; the steps are in `crates/hap-server/tests/interop/README.md`.

Seven fuzz targets cover both crates ([build.md](build.md) says how to run
them). The five pairing targets call `hap-pairing`'s public API directly, with
the harness playing the controller. The other two go through a `fuzzing`
module in `hap-server`.

## 7. Known quirks

Because `B` and `S` are hashed without leading zeros (section 3), and each
begins with a zero byte about once in 256 exchanges, a controller that pads
where this code does not would fail that one pair-setup with an authentication
error. Trying again uses fresh values and works. Existing pairings are not
affected, since pair-verify does not use SRP.

Events are not coalesced over a time window. Notifications that are already
queued get merged, but a burst of changes can still produce several events.
In the other direction, a connection that falls 1024 notifications behind
loses the ones it missed, silently.

When `/accessories` cannot read a live value it serves a placeholder: the
format's default, clamped to the characteristic's minimum. Home finds out the
real state when it reads the characteristic itself.

## 8. Debugging

Neither crate logs anything. What you can see from outside is `lights doctor`
and the replies themselves.

| Symptom | Where to look |
|---|---|
| Home cannot find the bridge at all | Discovery, not HAP; see [bonjour.md](bonjour.md) |
| Home finds the bridge but will not pair | The error code in the reply (section 3). Unavailable: the bridge is already paired, and `sf` is 0. MaxTries: 100 wrong codes, cleared by restarting the daemon. Busy: another connection holds pair-setup; it lets go within 30 s (section 5) |
| After a takeover, Home shows old, wrong or missing lights | `c#` is the same as the old bridge last advertised, or the old bridge is still running (section 2) |
| A controller on iOS 16 or later removes its pairing | Its stored id changed case (section 1) |
| Home finds the bridge but shows "No Response" for everything | Pair-verify is failing: the controller is not in `hap.json`, or the bridge is unpaired. In `lights doctor`, `homekit-txt` shows `sf=1` when unpaired, and `store` and `homekit-listener` show how many pairings and verified connections there are |
| One light shows "No Response" | Its driver reports the bulb unreachable. See `lights doctor` and the driver's notes |
| A controller cannot connect at all | `lights doctor` counts connections refused for coming from outside the home network |
| An event never arrives | Subscriptions are per connection and have to be sent again after every pair-verify. The writer's own connection is skipped. A connection 1024 notifications behind loses them (section 7) |

To chase a protocol problem without Apple Home in the loop, use the interop
run from section 6. It drives every step from a script and logs what the
server saw.
