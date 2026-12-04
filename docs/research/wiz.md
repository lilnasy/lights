# WiZ bulbs

WiZ bulbs speak a small JSON protocol over UDP on the local network, with no
authentication. This is what they actually send and expect, and how
`crates/wiz` finds them, drives them and decides whether a command took
effect.

The driver was written against Philips WiZ RGBW tunable bulbs. They have one
white channel, `w`; they also report a `c`, which the driver neither reads nor
sends. Their whites run from 2200 to 6500 K. That range is set per bulb, as
`kelvin` in `home.json`.

Two things shape most of the driver. A bulb's MAC is the only stable thing
about it: its address can change whenever it rejoins Wi-Fi, so addresses are
never stored and every bulb is found by MAC. And the driver's socket is bound
to every interface, so it reads a datagram only if the sender's address is on
the home network ([SECURITY.md](../../SECURITY.md)).

In the code, `attempts.rs` times one round of sends, `delivery.rs` follows one
want, `bulb.rs` holds everything about one bulb, `discovery.rs` does the
searching and `fleet.rs` routes between them. `lib.rs` lists the rest.

## Wire protocol

Each message is one compact JSON object in one UDP datagram, sent to port 38899
on the bulb. The driver does everything through a single socket bound to port
38900, so replies and pushes all arrive in the same place. Requests are written
byte for byte the way pywizlight writes them. Parsing is lenient: fields the
driver has no use for, `env` and `src` among them, are ignored.

### Reading the light

```json
{"method":"getPilot","params":{}}
{"method":"getPilot","env":"pro","result":{"mac":"020000000001","rssi":-62,"src":"udp","state":false,"sceneId":0,"r":255,"g":127,"b":0,"c":0,"w":0,"temp":0,"dimming":13}}
```

`dimming` is a percentage. `temp` is in kelvin, and is 0 or missing when the
bulb is showing a colour. `r`, `g`, `b` and `w` run 0–255. A `schdPsetId`
field appears while a rhythm is running.

### Setting the light

The driver sends five shapes of `setPilot`:

```json
{"method":"setPilot","params":{"state":false}}
{"method":"setPilot","params":{"state":true}}
{"method":"setPilot","params":{"dimming":18,"state":true}}
{"method":"setPilot","params":{"dimming":10,"temp":2700,"state":true}}
{"method":"setPilot","params":{"dimming":80,"r":255,"g":0,"b":0,"w":85,"state":true}}
```

The bulb answers `{"method":"setPilot","env":"pro","result":{"success":true}}`.
`success:false` means it refused. So does an error reply, which any request
can get:

```json
{"method":"getPilot","env":"pro","error":{"code":-32601,"message":"Method not found"}}
```

A `setPilot` reply carries no MAC and no request id. You can tell which bulb
sent it only from the sender's address, and you cannot tell which command it
answers at all. Much of [Reliability](#reliability) follows from this.

### Identity

`{"method":"getSystemConfig","params":{}}` gets a reply in the same envelope
with the bulb's MAC in `result.mac`. Discovery uses it to ask an address who
it is.

### Push

A bulb pushes its state to whoever has registered with it. `phoneIp` is the
Mac's address on the home network, and `phoneMac` is any 12 hex digits; the
driver picks them at random each time it starts. The bulb replies with its own
MAC, and from then on sends `syncPilot` to port 38900 at that address. The
code keeps WiZ's word for the registering side, so `phone_ip` and `phone_mac`
there mean the Mac.

```json
{"params":{"phoneIp":"192.0.2.10","register":true,"phoneMac":"0200000000fe"},"method":"registration"}
{"method":"registration","env":"pro","result":{"mac":"020000000001","success":true}}
{"method":"syncPilot","env":"pro","params":{"mac":"020000000001","rssi":-71,"src":"hb","state":false,"sceneId":0,"temp":6500,"dimming":100}}
```

Bulbs forget registrations, so the driver renews each one every 20 s, as
pywizlight does, and straight away when a bulb turns up at a new address. It
looks up the Mac's own address again at each renewal, since that can change
too. If the Mac has no address on the home network, no registration is sent at
all, nothing is pushed, and the driver is left polling each bulb every 30 s.

A bulb that has just booted says so with
`{"method":"firstBeat","env":"pro","params":{"mac":"..."}}`. By then it has
forgotten its registration, so the driver registers again, polls it, and
retries any command that was still pending.

## Mapping to the domain

The mapping copies Home Assistant's WiZ integration and pywizlight exactly.
A bulb gets the same bytes it would get from Home Assistant, and the Home app
shows the same values it would show through Home Assistant's HomeKit bridge.
That is deliberate: a home moved over from Home Assistant looks and behaves as
it did before, and the mapping has a reference to be tested against instead of
only agreeing with itself.

The reference is `crates/wiz/src/pywizlight_vectors.json`, produced by running
Home Assistant 2026.5.4's and pywizlight 0.6.3's own code. No generator is
committed. To add vectors, run those same versions with fixed inputs and
describe what you ran in the file's `_provenance` field.

Going to the bulb, a white becomes `temp`, clamped into the bulb's range, and
a colour becomes `r g b w` through the same hue/saturation → RGB → RGBW
conversion Home Assistant uses. `dimming` runs 10–100 and is never sent below
10, because the hardware cannot go lower.

Coming from the bulb, a non-zero `temp` wins over the RGBW channels. A
non-zero `sceneId`, or a `schdPsetId`, means a scene or rhythm is running; the
driver then reports power and brightness but keeps the last colour it knew,
and falls back to the scene's own colour only if it never knew one. A
`dimming` of 0 is shown as 1 %. A field missing from a message keeps its
previous value.

Like Home Assistant, the driver sends colour only when the colour changes.
What it sends depends on how the wanted state compares with the state the bulb
last reported:

| Wanted, against the last report | `params` sent |
|---|---|
| Off | `{"state":false}` |
| On, same colour and `dimming`, and the bulb was off | `{"state":true}` |
| On, same colour, any other case | `{"dimming":n,"state":true}` |
| On, different colour, or nothing reported yet | `dimming` with `temp` or `r g b w` |

This is what keeps scenes alive. A running scene or rhythm survives any
`setPilot` that names no colour, so changing brightness or power leaves it
running. So does picking the colour the Home app already shows, because that
is the last known colour and counts as unchanged. To leave a scene from the
Home app, pick a different colour.

## Discovery

WiZ discovery is normally a UDP broadcast that every bulb answers with its
MAC. On some networks broadcasts from the Mac never reach the bulbs even
though unicast to the same bulbs works, and there a broadcast finds nothing.
So the driver does both: it broadcasts, and it sweeps the subnet by unicast.
Either way the answer carries the bulb's MAC; the code calls such an answer,
and `firstBeat`, a `Hello`.

The broadcast is a burst of 3 `registration` messages, a second apart, with
`register:false`, which bulbs answer without registering anyone. It goes to
the home network's broadcast address, and the next burst starts 30 s after
the last message of the previous one, so bursts begin 32 s apart. The payload
is pywizlight's, byte for byte; `AAAAAAAAAAAA` and `1.2.3.4` are pywizlight's
placeholders.

```json
{"method":"registration","params":{"phoneMac":"AAAAAAAAAAAA","register":false,"phoneIp":"1.2.3.4","id":"1"}}
```

The sweep sends a `getSystemConfig` to one address after another, 10 ms apart
so it doesn't go out as a single burst. It covers at most the /24 around the
Mac's own address, even if the home network is larger: a /24 takes about
2.5 s at that pace, where a /16 would take 11 minutes. If the Mac has no
address on the home network there is nothing to sweep and only the broadcasts
go out.

A sweep runs every 30 s while any bulb is missing or offline, and every 5
minutes once they all answer, to catch a bulb that has quietly moved. An
unanswered poll or command brings both forward: a broadcast burst starts at
once unless one is under way, and so does a sweep unless one is already
running.

Any datagram carrying a tracked MAC moves that bulb to the sender's address.
If a datagram arrives from a tracked bulb's address but carries a different
MAC, even the MAC of a bulb the driver doesn't drive, the driver forgets the
tracked bulb's address and finds it again. Without that, the newcomer's
`setPilot` replies, which carry no MAC, would be credited to the wrong bulb.

## Reliability

Both halves below count misses. A miss is a poll or a command round that went
unanswered: the same datagram sent 4 times, 750 ms apart, with nothing back
after 3 s.

### Delivery

The hub gives the driver a want: the state a light should be in. Every want
has to end up settled, either confirmed or abandoned. The
[link contract](../../ARCHITECTURE.md#the-link-contract) has the rest.

A want is delivered in rounds, each one a `setPilot` worked out from the
bulb's latest reported state. A `setPilot` reply ends the round but confirms
nothing, because it has no id and a late reply to an older command must not
confirm a newer one. The reply makes the driver send a `getPilot`.

Only a reported state confirms a want: a push or a poll that matches what was
sent. A report that doesn't match starts the next round, unless a round is
still in flight, in which case that round carries on.

A want is abandoned when:

- it goes stale, which is more than 30 s after the hub decided it;
- a newer want replaces it;
- the bulb refuses it, with `success:false` or with an error reply that names
  `setPilot` or names no method (an error naming another method, such as
  `getPilot`, leaves the want alone);
- it is still unconfirmed after 3 rounds.

While a bulb is unreachable the driver doesn't keep sending into silence.
After a missed round, the next one starts only once the bulb has answered
something or turned up again, and if it never does, the want goes stale and is
settled that way.

### Liveness

State normally arrives by push. The driver polls with `getPilot` in three
cases: when a bulb has sent no state for 30 s, after a `setPilot` reply, and
when a bulb boots or turns up at a new address. Only a `getPilot` reply or a
`syncPilot` counts as state. Replies to discovery and registration do not, so
a bulb that answers nothing else is polled every 30 s.

Three misses in a row make a bulb offline, which is about 90 s when polling is
the only traffic. Any reply to a request, or a push, clears the count and
brings the bulb back online. Answering discovery does neither.

WiZ bulbs can get into a state where they answer discovery and registration
but ignore `getPilot` and `setPilot`, and they stay that way, or drop off
Wi-Fi altogether, until someone power-cycles them. Once such a bulb is offline
its note, which `lights doctor` shows on the light's line, reads "answers
discovery at 192.0.2.20 but not requests (deaf)". When the bulb answers again
the driver picks it up by itself, at whatever address it has by then.

If the Mac loses its ARP entry for a bulb, every send fails with "Host is
down". That is repaired outside this crate; see
[ARP repair](../../ARCHITECTURE.md#arp-repair).

## Probing by hand

`nc` is enough to talk to a bulb:

```sh
printf '{"method":"getPilot","params":{}}' | nc -u -w2 192.0.2.20 38899
```

`lights wiz-probe 192.0.2.20` asks the same question on its own socket, so it
works alongside a running daemon. From an ordinary shell, though, macOS Local
Network privacy silently blocks it, so a timeout there doesn't mean the bulb
is down. Root is exempt; see
[Why the daemon runs as root](../../ARCHITECTURE.md#why-the-daemon-runs-as-root).

`arp -an` shows whether the Mac can resolve the bulb's address at all. An
`(incomplete)` entry is the ARP problem above.

## Testing

Everything that decides what to send and when is pure, with time passed in,
so it is unit-tested without sockets. There are also two fuzz targets: one
feeds the crate a single datagram at a time, and the other feeds the whole
pure core datagrams from inside and outside the home network while time
passes. [build.md](build.md) explains how to run them.
