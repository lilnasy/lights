# Interop run: lights-hap-server against aiohomekit

The unit tests check the HAP server against itself. This run checks it against
someone else's controller: [aiohomekit](https://github.com/Jc2k/aiohomekit)
3.2.20, the library behind Home Assistant's `homekit_controller` integration.
It pairs with a test server, reads and writes a lamp, watches for an event and
unpairs again.

`scripts/check` doesn't run it, so run it yourself when you change pairing,
framing, HTTP or the JSON shapes. It was last run on 2026-11-30, and all ten
checks passed.

The server side is `examples/interop.rs`: the real server code with one
in-memory lamp and a throwaway identity. It controls no bulbs and doesn't
advertise over Bonjour, so it never shows up in the Home app. It accepts
connections only from loopback addresses (`127.0.0.0/8`), so the controller
runs on the same machine. The controller is the Python script at the bottom of
this page.

Paths like `examples/…` and `src/…` here are relative to `crates/hap-server/`.

## Setup

You need a Python environment with aiohomekit in it, made with Python 3.10 or
later, which aiohomekit 3.2.20 requires. Create it once:

```sh
python3 -m venv ~/interop-venv && ~/interop-venv/bin/pip install aiohomekit==3.2.20
```

## Running it

Run everything from the repository root.

**1. Build the example.** The binary is `target/debug/examples/interop`.

```sh
cargo build -p lights-hap-server --example interop
```

**2. Start it with a fresh throwaway identity.**

```sh
rm -rf /tmp/lights-interop && target/debug/examples/interop 127.0.0.1:51900 /tmp/lights-interop > /tmp/lights-interop.log 2>&1 < /dev/null &
sleep 1; cat /tmp/lights-interop.log
```

It prints two lines:

```text
device id 02:00:00:00:00:01, setup code 031-45-154, listening on 127.0.0.1:51900
txt […, ("sf", "1"), …]
```

The first line is printed before the server has the port; the `txt` line is the
one that says it is listening. `sf` is 1 while the server is unpaired.

**3. Run the controller script** with the device id and setup code from step 2.
The script compares the id exactly, so copy it as printed, in upper case, and
keep the dashes in the code.

```sh
DEVICE_ID=02:00:00:00:00:01
SETUP_CODE=031-45-154
sed -n '/^```python$/,/^```$/p' crates/hap-server/tests/interop/README.md | sed '1d;$d' | ~/interop-venv/bin/python - "$DEVICE_ID" "$SETUP_CODE" 51900
```

A good run takes a couple of seconds, prints ten lines and exits:

```text
PASS identify while unpaired
PASS pair-setup
PASS pair-verify + /accessories
PASS read
PASS missing is -70409
PASS write
PASS event on the other connection
PASS read back
PASS list pairings
PASS remove pairing
```

**4. Look at what the server saw, then stop it.**

```sh
cat /tmp/lights-interop.log; pkill -x interop; rm -rf /tmp/lights-interop /tmp/lights-interop.log
```

After a good run the log has added, in this order:

```text
identify accessory 1
txt […, ("sf", "0"), …]
write from connection N: [four values]
txt […, ("sf", "1"), …]
```

## What the checks exercise

`pair-verify + /accessories` is the first request on the encrypted session, so
it passes only if the switch from plaintext to encrypted frames happened at the
right moment. Its response is also the only one in the run too long for a
single 1024-byte frame; every other response fits in one. `missing is -70409`
asks for a characteristic that doesn't exist and expects HAP's "does not
exist" status. `write` sets four values in one request, which the server log
should show as one write. `event on the other connection` waits for the
resulting event on a second connection that subscribed first; that `EVENT` is
the only frame the server sends without being asked. `remove pairing` removes
the pairing the script is using, so the server has to send its response before
it closes the connection.

## When it fails

A check that gets the wrong answer prints `FAIL`, the label and what it got,
and the script stops. Most failures don't get that far: aiohomekit raises, and
you get a Python traceback instead.

For a framing change, the usual one is a frame aiohomekit can't decrypt. It
raises `Could not decrypt block` and the request that was waiting fails with
`AccessoryDisconnectedError`. A frame with the wrong length can instead leave
aiohomekit waiting for bytes that never come. It gives up on a request after
30 seconds and on a connection attempt after 10, so a run that has printed
nothing for a minute is not going to.

After any failure, run step 4, then steps 2 and 3 again. A failed run usually
leaves the server paired, and a leftover server still holds port 51900.

| Symptom | Where to look |
|---|---|
| Step 2 prints an identity line, then an address-in-use error and no `txt` line | A server from an earlier run is still up. Step 3 would talk to that one and fail at identify or pair-setup. Run step 4 and start again. |
| The script cannot connect | Whether step 2 printed the `txt` line, and whether the port matches. |
| A traceback from `async_identify` | The server is already paired, from an earlier run. Run step 4 and start again. |
| A traceback from `finish(PIN)`, or `FAIL pair-setup` | Check the id and code against step 2's output first. Then compare the exchange with pyhap's `hap_handler.py` (`_pairing_one/two/three`). |
| `Could not decrypt block`, `AccessoryDisconnectedError`, or a hang after pair-verify | The session cipher in `crates/hap-pairing/src/cipher.rs`, or the switch from plaintext to frames in `src/transport.rs`. |
| `FAIL event ...` | How events reach subscribed connections, in `src/router.rs`. |

## The controller script

```python
"""Pair with, use and unpair the lights interop server, via aiohomekit."""

import asyncio
import sys

from aiohomekit.characteristic_cache import CharacteristicCacheMemory
from aiohomekit.controller.ip.discovery import IpDiscovery
from aiohomekit.controller.ip.pairing import IpPairing
from aiohomekit.model import Categories
from aiohomekit.model.feature_flags import FeatureFlags
from aiohomekit.model.status_flags import StatusFlags
from aiohomekit.zeroconf import HomeKitService

DEVICE_ID, PIN, PORT = sys.argv[1], sys.argv[2], int(sys.argv[3])
HOST = "127.0.0.1"
ON, BRIGHTNESS, HUE, SATURATION = (2, 10), (2, 11), (2, 12), (2, 13)


class Controller:
    """The two attributes IpDiscovery and IpPairing use; no Zeroconf."""

    def __init__(self):
        self.pairings = {}
        self._char_cache = CharacteristicCacheMemory()


def check(label, ok, detail=""):
    print("PASS" if ok else "FAIL", label, detail if not ok else "", flush=True)
    if not ok:
        raise SystemExit(1)


def description():
    return HomeKitService(
        name="Lights Interop", id=DEVICE_ID.lower(), model="Lights Interop",
        feature_flags=FeatureFlags(0), status_flags=StatusFlags.UNPAIRED,
        config_num=1, state_num=1, category=Categories.BRIDGE,
        protocol_version="1.1", type="_hap._tcp.local.",
        address=HOST, addresses=[HOST], port=PORT,
    )


async def main():
    controller = Controller()
    discovery = IpDiscovery(controller, description())
    check("identify while unpaired", await discovery.async_identify())
    finish = await discovery.async_start_pairing("interop")
    pairing = await finish(PIN)
    check("pair-setup", pairing.pairing_data["AccessoryPairingID"] == DEVICE_ID)

    accessories = await pairing.list_accessories_and_characteristics()
    check("pair-verify + /accessories", [a["aid"] for a in accessories] == [1, 2], accessories)
    values = await pairing.get_characteristics([ON, BRIGHTNESS])
    check("read", values[ON]["value"] is False and values[BRIGHTNESS]["value"] == 100, values)
    missing = await pairing.get_characteristics([(2, 99)])
    check("missing is -70409", missing[(2, 99)].get("status") == -70409, missing)

    watcher = IpPairing(controller, dict(pairing.pairing_data))
    events = []
    watcher.dispatcher_connect(events.append)
    await watcher.subscribe([ON, BRIGHTNESS])
    failed = await pairing.put_characteristics(
        [(*ON, True), (*BRIGHTNESS, 42), (*HUE, 120.4), (*SATURATION, 50)]
    )
    check("write", failed == {}, failed)
    await asyncio.sleep(1)
    check("event on the other connection", any(e.get(ON, {}).get("value") is True for e in events), events)
    values = await pairing.get_characteristics([ON, BRIGHTNESS, HUE])
    check("read back", (values[ON]["value"], values[BRIGHTNESS]["value"], values[HUE]["value"]) == (True, 42, 120), values)

    listed = await pairing.list_pairings()
    ours = pairing.pairing_data["iOSPairingId"]
    check("list pairings", [(p["pairingId"], p["controllerType"]) for p in listed] == [(ours, "admin")], listed)
    await watcher.close()
    check("remove pairing", await pairing.remove_pairing(ours))
    await pairing.close()


asyncio.run(main())
```

Step 3 extracts this script with `sed`, so keep it the only `python` block in
the file.
