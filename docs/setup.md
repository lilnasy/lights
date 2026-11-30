# Setting up lights

These steps take you from an empty checkout to your bulbs in Apple Home. Do
them in order, because each one checks that the earlier ones were done.

Run every command as yourself, and use `sudo` only where a command is shown
with it.

Everything about your home is kept outside the repository, in the state
directory `~/Library/Application Support/lights/`. It holds `home.json`,
`secrets.json`, `hap.json` and `mode`, each introduced below.

## 1. Requirements

- An Apple Silicon Mac on the same IPv4 network as the bulbs, running
  macOS 14 or later, that stays awake.
- An admin password on the Mac, because the daemon is installed with `sudo`.
- WiZ RGBW tunable bulbs, or Tuya RGB+CCT bulbs that speak local protocol 3.5.
  Step 3 shows how to check a Tuya bulb's version.
- These tools on the Mac, to build the program:

  | Tool | Where it comes from |
  |---|---|
  | The Xcode command-line tools, which provide the linker and git | `xcode-select --install` |
  | Rust, through rustup | rustup.rs |
  | `cargo-deny` | `cargo install cargo-deny --locked` |

  The first build makes rustup install the Rust version pinned in
  `rust-toolchain.toml`, together with the Mac target.
- Access to github.com from the Mac. The build fetches a database of known
  vulnerabilities, the RustSec advisory database, from there.

## 2. Build

```sh
scripts/build-mac         # audits dependencies, builds, signs, writes dist/lights
```

`scripts/build-mac` stops before building if the audit finds a known
vulnerability in a dependency. Until step 6, the binary is `dist/lights`.

## 3. Describe your home in `home.json`

```sh
mkdir -p -m 700 ~/Library/Application\ Support/lights
cp deploy/home.example.json ~/Library/Application\ Support/lights/home.json
```

Then edit the copy. This is the example, shortened to one WiZ light:

```json
{
  "bridge": {
    "name": "Example Bridge",
    "hostname": "example-bridge.local.",
    "port": 51826,
    "lan": { "network": "192.0.2.0", "prefix": 24 },
    "info": { "manufacturer": "lights", "model": "Bridge",
              "serial": "example-bridge", "firmware": "0.1.0" }
  },
  "lights": [
    {
      "slug": "reading-lamp",
      "name": "Reading Lamp",
      "device": { "kind": "wiz", "mac": "02:00:00:00:00:01" },
      "kelvin": { "warmest": 2200, "coolest": 6500 },
      "homekit": {
        "aid": 2,
        "info": { "manufacturer": "Example Lighting", "model": "RGBW-1",
                  "name": "Reading Lamp", "serial": "example-0001",
                  "firmware": "1.0.0", "hardware": "1.0" },
        "lightbulb": { "service": 9, "on": 10, "brightness": 11, "hue": 12,
                       "saturation": 13, "color_temperature": 14 }
      }
    }
  ]
}
```

A Tuya light differs in `device`. This one has no hardware revision, which
changes the `lightbulb` numbers:

```json
"device": { "kind": "tuya", "device_id": "example0tuya0device01", "mac": "02:00:00:00:00:03" },
"lightbulb": { "service": 8, "on": 9, "brightness": 10, "hue": 11, "saturation": 12, "color_temperature": 13 }
```

Every field is required unless marked optional, and an unknown or misspelt key
is an error.

| Field | Meaning | Rule |
|---|---|---|
| `bridge.name` | The bridge's name in Home | 1–63 bytes (63 characters if ASCII). It is also the Bonjour name |
| `bridge.hostname` | A host name of its own that the bridge publishes for this Mac | One label of at most 63 bytes, then `.local.` (with the final dot) |
| `bridge.port` | TCP port controllers connect to | 1–65535. Controllers remember it, so choose once |
| `bridge.lan.network`, `.prefix` | Your home network | Prefix 8–30; no host bits set in `network`; not loopback |
| `bridge.info.manufacturer`, `model`, `serial`, `firmware` | What the bridge says about itself | Each 1–64 characters |
| `lights` | The lights, in display order | At least one |
| `slug` | The light's command-line name | Lowercase letters, digits and dashes; unique |
| `name` | The name people know it by | 1–64 characters |
| `device.kind` | `"wiz"` or `"tuya"` | |
| `device.mac` | The bulb's hardware address | 6 hex bytes; `:` or `-` separators optional. Must be right for every light, Tuya included |
| `device.device_id` | Tuya only: the device id | ASCII letters and digits |
| `kelvin.warmest`, `.coolest` | The white range the bulb can produce | Each 1000–10000; `warmest` ≤ `coolest` |
| `homekit.aid` | The accessory id (AID) | Not 0, not 1 (the bridge); unique |
| `homekit.info.manufacturer`, `model`, `name`, `serial`, `firmware` | The accessory's details in Home | Each 1–64 characters |
| `homekit.info.hardware` | Optional hardware revision | 1–64 characters if present |
| `homekit.lightbulb.*` | Instance ids (IIDs) of the light's service and its values | `service` is 9 with `hardware`, 8 without. `on`, `brightness`, `hue`, `saturation`, `color_temperature` are the next five numbers, in that order |

### The home network

The daemon takes traffic only from addresses on `bridge.lan`. A HomeKit
controller or a bulb with an address outside it is ignored. Set it to the
network your router hands out addresses from, for example `192.0.2.0` with
prefix `24`.

Keep WiZ bulbs in the same /24 as the Mac. On a larger network, a WiZ bulb
outside that /24 is found only if the Mac's broadcasts reach it, and on some
networks they do not.

### Where the values come from

- **MAC address.** Your router's client list shows it for any bulb, and the WiZ
  app shows it in a bulb's device details. A WiZ bulb also reports its own:
  `printf '{"method":"getSystemConfig","params":{}}' | nc -u -w2 <bulb ip> 38899`.
- **Tuya device id and local key** (the key is for step 4). They come from your
  Tuya account, through tinytuya, a Python tool.
  - `python -m tinytuya wizard` lists each device's id and local key. It needs
    a Tuya IoT Platform cloud project linked to your Smart Life or Tuya app
    account.
  - `python -m tinytuya scan`, run on a computer on the home network, lists the
    bulbs there with their protocol version. Only version 3.5 works.

### Choosing AIDs and IIDs

Apple Home files rooms, names and scenes under these numbers, so they must not
change once the bridge is paired.

For a fresh setup, give each light any unique AID from 2 up, and the IID layout
from the last table row: 9–14 if you include `hardware`, 8–13 if you don't.

If you are taking over from Home Assistant's HomeKit Bridge, every light must
keep the AID the old bridge served. The AIDs are in
`.storage/homekit.<entry id>.aids`, under `allocations`. Each key there is
`<platform>.<domain>.<unique id>` for an entity, or the entity id for an entity
without a unique id, and `.storage/core.entity_registry` says which entity has
a given unique id. Include `hardware` only if the light's old accessory had a
hardware revision, because that decides between the two IID layouts.

A bridge that numbered its accessories differently from Home Assistant cannot
be taken over.

### Check the file

Run `dist/lights help`. Once the file is valid, its `lights:` line lists your
slugs. If the file is not valid, that line shows the exact error.

## 4. Secrets

Tuya bulbs need their local key (16 characters) in `secrets.json`, under the
`device_id` used in `home.json`. Skip this step if you have no Tuya bulbs, or if
you will run `lights import-ha` in step 5, which writes the file.

```json
{ "tuya": { "example0tuya0device01": "0123456789abcdef" } }
```

Make the file readable only by you:

```sh
chmod 600 ~/Library/Application\ Support/lights/secrets.json
```

## 5. Bridge identity

Choose one of the two. Both write `hap.json` and refuse to replace an existing
one without `--force`.

### Fresh identity

Apple Home will pair with the bridge from scratch:

```sh
dist/lights init
```

It prints the setup code. `lights pairing-code` shows it again.

### Keep a Home Assistant HomeKit Bridge pairing

Apple Home keeps its rooms and scenes and does not pair again. Copy two files
from Home Assistant to the Mac:

- the HomeKit integration's state file for that bridge, typically
  `.storage/homekit.<entry id>.state`;
- `.storage/core.config_entries`.

Then:

```sh
dist/lights import-ha --homekit-state homekit.state --config-entries core.config_entries
```

`home.json` must already exist. The command takes the identity and the
pairings from the state file, and the local key of every Tuya light in
`home.json` from that light's `tuya_local` entry in `core.config_entries`. It
fails if a Tuya light has no such entry, and it refuses to overwrite an
existing `secrets.json` as well as `hap.json`. It prints what it imported,
without secrets. The setup code is new.

Delete the copied files afterwards, because the state file holds the bridge's
private key.

Stop the old bridge before step 7. Only one bridge may serve the identity. A
Tuya bulb also accepts only one local connection, so anything else that
controls it locally, such as `tuya_local`, must stop too.

If the old bridge kept running after you took the copy, its configuration
number (`c#`) may have moved on, and controllers would then keep their old
list of lights. Before step 7, raise `config_number` in `hap.json` above what
the old bridge last advertised. Section 2 of the [HAP notes](research/hap.md)
explains why.

## 6. Install

The installer refuses a daemon that would serve HomeKit straight away, so pick
`drivers` mode first. In that mode the daemon talks to the WiZ bulbs but runs no
HomeKit server and no Tuya driver.

```sh
dist/lights mode drivers
sudo scripts/install
```

`install` needs `dist/lights`, `home.json` and `hap.json`. It copies the binary
to `/usr/local/libexec/lights/lights` and starts the daemon as root.

The installed binary is not on your `PATH`. Give it an alias before you go on,
and add the line to your shell profile to keep it:

```sh
alias lights=/usr/local/libexec/lights/lights
```

Then check:

```sh
lights status     # one line per light: power, brightness, colour, address
lights doctor     # every health check; exit 1 if any fails
```

Each WiZ bulb should soon be online with an address. For now, `doctor` shows
"skipped in drivers mode" for Tuya lights and the HomeKit checks.

## 7. Go live

```sh
lights mode bridge
```

The daemon restarts with everything running: the Tuya driver, the HomeKit
server and its Bonjour advertisement.

With a fresh identity, choose Add Accessory in the Home app. Home asks for the
8-digit setup code, which `lights pairing-code` shows, and warns that the
accessory is not certified. Add it anyway. Until you pair, `lights doctor`
fails its `homekit-txt` check with "not paired", which is expected.

With an imported identity there is nothing to do. The controllers find the
bridge and reconnect on their own. `lights doctor` should show `homekit-txt`
as paired and, soon, verified connections under `homekit-listener`.

## 8. Day to day

| Command | Does |
|---|---|
| `lights status` | Shows every light's state and address |
| `lights set reading-lamp on 40% 2700K` | Changes one light; also `off`, `hue=<0-359>`, `sat=<0-100>` |
| `lights doctor` | Runs the health checks |
| `lights restart` | Makes the daemon exit; it starts again within about 10 s. Use it after editing `home.json` or `secrets.json` |
| `lights mode [standby\|drivers\|bridge]` | Prints the mode, or sets it and restarts the daemon |
| `lights pairing-code` | Shows the setup code and whether the bridge is paired |
| `lights wiz-probe <ip>` | Asks one WiZ bulb for its state, bypassing the daemon |

`--json` gives machine-readable output. `lights help` lists everything.

To follow the log, run `tail -f /Library/Logs/lights/lights.log`.

To update, pull and run `scripts/build-mac`, then `sudo scripts/deploy`. It
keeps the old binary beside the new one as `lights.previous` and restarts the
daemon. It replaces only the binary. When an update changes the LaunchDaemon
itself, such as where the log goes, run `sudo scripts/install` again instead.
The installer refuses `bridge` mode, so run `lights mode drivers` first and
`lights mode bridge` afterwards.

To remove lights, run `sudo scripts/uninstall`. It removes the daemon and the
binary. State and logs stay, and Home shows the lights as "No Response" until
you install again.

Back up `hap.json`, and store the copy as a secret. Nothing else holds the
pairing, and losing it means pairing again and rebuilding rooms and scenes.

## 9. Troubleshooting

Start with `lights doctor`. It names each check, and a failing check says what
is wrong. Each light has its own line with its address and a note. If the
daemon does not answer at all, run
`launchctl print system/local.lights | grep -E 'state|pid|last exit'`, then read
the log.

### A bulb is not found

- Check `device.mac` (WiZ) or `device.device_id` (Tuya) in `home.json`, and that
  the bulb's address is on the home network in `bridge.lan`.
- Power-cycle the bulb. WiZ bulbs can drop off Wi-Fi or stop answering until
  you do. The daemon then finds the bulb again on its own, at whatever address
  it has.
- **WiZ, on a network larger than a /24.** Move the bulb into the /24 that holds
  the Mac's address, for example with a DHCP reservation.
- **Tuya, never gets an address.** The bulb may speak another protocol version.
  Check with `python -m tinytuya scan`; only 3.5 works.
- **Tuya, a note about a missing local key.** `secrets.json` has no entry for
  that `device_id`. Add it, then run `lights restart`.
- **Tuya, connects and drops repeatedly.** Another local client may hold the
  bulb's one connection. Stop that client.

### A bulb went offline after the Mac's Wi-Fi restarted

macOS can lose track of some 2.4 GHz bulbs after its Wi-Fi restarts. `arp -an`
shows the bulb's address as `(incomplete)`, and the light's note in
`lights doctor` says sending failed with "Host is down".

The daemon repairs this on its own, using the light's `mac` from `home.json`.
Allow a couple of minutes. If the light stays offline:

- Check the light's `mac` in `home.json`. This applies to Tuya lights too.
- If the log says the address `is held by` another MAC, either another device
  now has that address or the `mac` in `home.json` is wrong. The daemon does
  not replace an entry that already resolves.
- To set the entry by hand, with the bulb's address and MAC:

  ```sh
  sudo arp -d 192.0.2.20
  sudo arp -s 192.0.2.20 02:00:00:00:00:01 temp
  ```

### "No Response" in Home

- **All lights, on every device.** The daemon is not in `bridge` mode or not
  running, the Mac is asleep, the Mac has no address on the home network (the
  `lan-address` check), or the `bonjour` check is failing.
- **All lights on iPhones and iPads, while the Mac's own Home app works.** The
  phones cannot find the bridge. Some Wi-Fi routers stop passing the phones'
  searches on to the Mac after a while. The daemon counters this once a minute.
  - If the log says `could not keep this Mac subscribed to Bonjour`, the line
    gives the reason. The daemon must run as root for this to work.
  - Turning the Mac's Wi-Fi off and on restores things until the router forgets
    again.
- **A device on another network.** `lights doctor` shows a rising "refused"
  count under `homekit-listener` when something outside `bridge.lan` tries to
  connect, for example from a guest network or a VPN. Put the device on the
  home network, or correct `bridge.lan`.
- **One light.** That bulb is offline. Read its doctor line and the sections
  above.
- **Wrong or missing lights after an import.** The old bridge is still running,
  or `c#` is not above what it advertised (step 5).

### A probe from your shell times out

macOS blocks local-network traffic from programs started in a terminal, so
`lights wiz-probe` can time out although the bulb is fine. The daemon is not
affected. Apple's own `nc` is not blocked, so use it to ask a WiZ bulb directly:

```sh
printf '{"method":"getPilot","params":{}}' | nc -u -w2 192.0.2.20 38899
```
