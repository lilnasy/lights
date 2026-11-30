# Interop run: lights-hap-server against aiohomekit

This checks the server against a separate HAP controller implementation:
[aiohomekit](https://github.com/Jc2k/aiohomekit), the library Home Assistant's
`homekit_controller` integration uses, version 3.2.20.

It is not part of `scripts/check`. Run it by hand after changes to pairing,
framing, HTTP or JSON shapes. It was last run on 2026-11-30, and all ten checks
passed.

## What it covers

| Check | HAP behaviour checked |
|---|---|
| Identify | Allowed while unpaired |
| Pair-setup | The whole exchange; the bridge shows as paired only after its last message is sent |
| Pair-verify, then encrypted requests | The last pair-verify response in plaintext, then encrypted frames |
| `/accessories` | The JSON shape aiohomekit parses |
| Reading characteristics | The values and the optional per-entry fields |
| An unknown characteristic | The "does not exist" status |
| Writing four values at once | One write reaches the backend |
| A second verified connection, subscribed | The event arrives there, not at the writer |
| List pairings | The admin pairing, its id echoed byte-for-byte |
| Remove own pairing | The response first, then the connection closes |

## What runs

The server is `examples/interop.rs`. It is the real server code with one
in-memory lamp and a throwaway identity in place of the production one. It has
no bulbs and no Bonjour advertisement, so it does not appear in Apple Home. It
listens on `127.0.0.1` only, so the controller has to run on the same machine.

The controller is the script at the end of this file, run by a Python that has
aiohomekit installed.

## Python environment

Create the environment once:

```sh
python3 -m venv ~/interop-venv && ~/interop-venv/bin/pip install aiohomekit==3.2.20
```

## Steps

Run these from the repository root.

```sh
# 1. Build the example (the binary is target/debug/examples/interop).
cargo build -p lights-hap-server --example interop

# 2. Start it with a fresh throwaway identity; note the device id and setup code.
rm -rf /tmp/lights-interop && target/debug/examples/interop 127.0.0.1:51900 /tmp/lights-interop > /tmp/lights-interop.log 2>&1 < /dev/null &
sleep 1; cat /tmp/lights-interop.log

# 3. Run the controller script (device id and setup code from step 2).
sed -n '/^```python$/,/^```$/p' crates/hap-server/tests/interop/README.md | sed '1d;$d' | ~/interop-venv/bin/python - <DEVICE-ID> <SETUP-CODE> 51900

# 4. Look at what the server saw, then stop it.
cat /tmp/lights-interop.log; pkill -x interop; rm -rf /tmp/lights-interop /tmp/lights-interop.log
```

Step 2 prints the identity line, with the device id and the setup code, then
the initial TXT record, in which `sf` is 1 (unpaired).

Step 3 extracts the script from this file, so keep it as the file's only
`python` code block. Every line it prints starts with `PASS` or `FAIL`, and it
stops at the first `FAIL`.

Step 4 shows each write, each identify and each TXT change the server saw. `sf`
goes to 0 on pairing and back to 1 after the final remove.

## If something fails

Run step 4 before retrying. A server left running from step 2 holds port 51900,
so a second one cannot start.

| Symptom | Where to look |
|---|---|
| `FAIL pair-setup`, or an exception in `perform_pair_setup_part*` | Compare the exchange with pyhap's `hap_handler.py` (`_pairing_one/two/three`). |
| It hangs after pair-verify | The session cipher, or the switch from plaintext to frames in `src/transport.rs`. |
| `FAIL event ...` | The server log for the write's origin, and how events are routed in `src/router.rs`. |
| The script cannot connect | Whether step 2 printed the identity line, and whether the port matches. |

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
