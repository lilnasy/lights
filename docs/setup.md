# Setting up lights

Clone the repository and run every command here from inside it, as yourself,
with `sudo` only where it is shown. Do the steps in order; they end with your
bulbs in Apple Home.

Nothing about your home goes in the repository. It all lives in
`~/Library/Application Support/lights/`.

## 1. Requirements

You need an Apple Silicon Mac running macOS 14 or later, on the same network
as the bulbs, that stays awake. A sleeping Mac means "No Response" in Home.
You also need its admin password for the install step.

The bulbs can be WiZ RGBW tunable bulbs, or Tuya RGB+CCT bulbs that speak
local protocol 3.5. Step 3 shows how to check which version a Tuya bulb
speaks.

You build the program yourself, so the Mac needs:

| Tool | How to get it |
|---|---|
| The Xcode command-line tools | `xcode-select --install` |
| Rust, through rustup | `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh` |
| `cargo-deny` | `cargo install cargo-deny --locked` |

Rust has to come from rustup. Homebrew's `rust` won't do, because only rustup
reads `rust-toolchain.toml`, where the project pins its Rust version. Open a
new terminal after installing rustup so that `cargo` is on your `PATH`.

## 2. Build

```sh
scripts/build-mac
```

This checks the dependencies for known vulnerabilities, builds, signs the
result and leaves it at `dist/lights`. The check downloads the RustSec
advisory database from github.com, so the Mac has to be online, and the script
stops without building if the check finds something. The first build also
downloads the Rust version the project pins.

Until step 6 you run the program as `dist/lights`.

## 3. Describe your home in `home.json`

Start from the example:

```sh
mkdir -p -m 700 ~/Library/Application\ Support/lights
cp deploy/home.example.json ~/Library/Application\ Support/lights/home.json
```

Then edit your copy. Here is the example cut down to one WiZ light:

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

A Tuya light has a different `device`. The one below also leaves out
`hardware`, which shifts its `lightbulb` numbers down by one:

```json
"device": { "kind": "tuya", "device_id": "example0tuya0device01", "mac": "02:00:00:00:00:03" },
"lightbulb": { "service": 8, "on": 9, "brightness": 10, "hue": 11, "saturation": 12, "color_temperature": 13 }
```

Every field is required unless the table says optional, and an unknown or
misspelt key is an error.

| Field | Meaning | Rule |
|---|---|---|
| `bridge.name` | The bridge's name in Home | Up to 63 characters (fewer with accented letters or emoji). It is also the Bonjour name |
| `bridge.hostname` | A host name the bridge publishes for this Mac; make one up | One label of at most 63 bytes, then `.local.` (with the final dot) |
| `bridge.port` | The TCP port Home connects to | 1–65535. Home remembers it, so choose once |
| `bridge.lan.network`, `.prefix` | Your home network | Prefix 8–30; `network` is the network's own address (`192.0.2.0`, not `192.0.2.37`); not loopback. See below |
| `bridge.info.manufacturer`, `model`, `serial`, `firmware` | What the bridge says about itself; yours to make up | Each 1–64 characters |
| `lights` | The lights, in display order | At least one |
| `slug` | The light's name on the command line | Lowercase letters, digits and dashes; unique |
| `name` | The name people know it by | 1–64 characters |
| `device.kind` | `"wiz"` or `"tuya"` | |
| `device.mac` | The bulb's MAC address | 6 hex bytes; `:` or `-` separators optional. Must be right for every light, Tuya included |
| `device.device_id` | Tuya only: the device id | ASCII letters and digits |
| `kelvin.warmest`, `.coolest` | The range of whites the bulb can produce | Each 1000–10000; `warmest` ≤ `coolest` |
| `homekit.aid` | The accessory id (AID) | Not 0, not 1 (the bridge); unique |
| `homekit.info.manufacturer`, `model`, `name`, `serial`, `firmware` | The light's details in Home; yours to make up | Each 1–64 characters |
| `homekit.info.hardware` | Optional hardware revision | 1–64 characters if present |
| `homekit.lightbulb.*` | Instance ids (IIDs) of the light's service and its values | `service` is 9 with `hardware`, 8 without. `on`, `brightness`, `hue`, `saturation`, `color_temperature` are the next five numbers, in that order |

### The home network

Set `bridge.lan` to the network your router hands out addresses on. The daemon
ignores everything from outside it, whether that is a bulb or an iPhone trying
to control one.

To work it out, look up the Mac's IP address and subnet mask in System
Settings, under Network, in the details of the connection it uses. If the
address is `192.0.2.37` and the mask is `255.255.255.0`, the first three
numbers name the network: `network` is `192.0.2.0` and `prefix` is `24`. Most
home networks have that mask.

If your network is larger than a /24, give the WiZ bulbs addresses in the same
/24 as the Mac. One outside it may not be found.

### Where the values come from

Your router's list of connected devices shows every bulb's MAC address. For a
WiZ bulb the WiZ app shows it too, under the bulb's device details, or you can
ask the bulb, with its address in place of `192.0.2.20`:

```sh
printf '{"method":"getSystemConfig","params":{}}' | nc -u -w2 192.0.2.20 38899
```

A Tuya bulb's device id and local key (the key is for step 4) come from your
Tuya account, and the usual way to get them is tinytuya, a Python tool.
Install it in a directory of its own:

```sh
python3 -m venv ~/tinytuya
~/tinytuya/bin/pip install tinytuya
cd ~/tinytuya
bin/python -m tinytuya wizard
bin/python -m tinytuya scan
```

Run both from `~/tinytuya`, not from the repository: the wizard saves what it
finds in the current directory, in files that hold the local keys and your
cloud project's API secret.

`wizard` lists each device's id and local key. It needs a cloud project on
the Tuya IoT Platform, linked to your Smart Life or Tuya app account. `scan`
lists the bulbs on your network and their protocol version, which has to be
3.5 for a bulb to work.

For `kelvin`, use the range on the bulb's box or spec sheet. The example's
2200–6500 is right for WiZ tunable bulbs.

### Choosing AIDs and IIDs

Home keeps each light's room, name and scenes against these numbers. Once the
bridge is paired, don't change them.

**Fresh setup.** Give each light any unique AID from 2 up. Keep `hardware`
and give every light the `lightbulb` block shown above, 9 to 14, unchanged;
the numbers are the same for each light.

**Taking over from Home Assistant's HomeKit Bridge.** Each light has to keep
the AID it had there. Home Assistant stores them in
`.storage/homekit.<entry id>.aids`, under `allocations`. Each key is
`<platform>.<domain>.<unique id>`, or the entity id for an entity that has no
unique id, and `.storage/core.entity_registry` tells you which entity a unique
id belongs to. Include `hardware` only for a light whose old accessory had a
hardware revision, so that it gets the same IIDs as before.

### Check the file

Run `dist/lights help` and look at the `lights:` line near the end. It lists
your slugs if the file is valid, and the exact error if it is not.

## 4. Secrets

Skip this step if you have no Tuya bulbs. If you are going to use
`dist/lights import-ha` in step 5, you must skip it: the import writes
`secrets.json` itself and stops if the file is already there.

Otherwise, each Tuya bulb's local key (16 characters) goes in `secrets.json`, next to
`home.json`, under the same `device_id`:

```json
{ "tuya": { "example0tuya0device01": "0123456789abcdef" } }
```

Make the file readable only by you:

```sh
chmod 600 ~/Library/Application\ Support/lights/secrets.json
```

## 5. Bridge identity

The identity is what Home pairs with, and it lives in `hap.json`. Either
create a new one, or bring your existing one over from Home Assistant.

### Fresh identity

```sh
dist/lights init
```

This prints the setup code you will type into Home in step 7.
`dist/lights pairing-code` shows it again whenever you need it. `init` won't
replace an existing `hap.json` unless you add `--force`. That is all for a
fresh setup; go on to step 6.

### Keep a Home Assistant HomeKit Bridge pairing

Only for taking over from Home Assistant. This way Home never notices the
change: you don't pair again, and rooms and
scenes stay as they are. Copy two files from Home Assistant to the Mac:

- the HomeKit integration's state file for that bridge, typically
  `.storage/homekit.<entry id>.state`;
- `.storage/core.config_entries`.

Then, with `home.json` already written:

```sh
dist/lights import-ha --homekit-state homekit.state --config-entries core.config_entries
```

The identity and pairings come from the state file. The local key of each
Tuya light in `home.json` comes from its `tuya_local` entry in
`core.config_entries`, and the import fails if a Tuya light has none. It
stops if `hap.json` or `secrets.json` already exists; with `--force` it
replaces both. When it finishes it prints what it imported, without the
secrets. The setup code is a new one, not Home Assistant's.

Delete the two copies afterwards. The state file contains the bridge's private
key.

Stop the old bridge before step 7, because two bridges cannot share one
identity. Stop `tuya_local` as well, or anything else that controls the Tuya
bulbs locally: a Tuya bulb accepts only one local connection.

If the old bridge kept running after you copied its files, its configuration
number (`c#`) may have gone up since. Home would then keep its old list of
lights. Before step 7, raise `config_number` in `hap.json` above the last
value the old bridge advertised. Section 2 of the
[HAP notes](research/hap.md) has the details.

## 6. Install

The daemon has three modes. `standby` does nothing but answer the command
line, `drivers` also talks to the WiZ bulbs, and `bridge` runs everything,
HomeKit and Tuya included. The installer refuses to install in `bridge` mode.
Start in `drivers`: it lets you confirm that the WiZ bulbs are found before
anything shows up in Home.

```sh
dist/lights mode drivers
sudo scripts/install
```

The first command prints `mode drivers written; no daemon is running; it
applies at next start`, which is what you want at this point.

The installer needs `dist/lights`, `home.json` and `hap.json` to exist. It
copies the binary to `/usr/local/libexec/lights/lights` and starts the daemon,
which runs as root and starts again at boot.

That directory is not on your `PATH`, so set an alias, and put the same line
in your shell profile:

```sh
alias lights=/usr/local/libexec/lights/lights
```

Now check that it works:

```sh
lights status
lights doctor
```

`status` prints one line per light: power, brightness, colour and address.
`doctor` runs every health check and exits with 1 if any fails.

Each WiZ bulb should soon be online with an address. The checks that only
apply in `bridge` mode say "skipped in drivers mode" for now.

## 7. Go live

```sh
lights mode bridge
```

The daemon restarts with Tuya and HomeKit running.

With a fresh identity, open the Home app and choose Add Accessory. Home opens
the camera to scan a code; tap "More options…" instead, pick the bridge, and
type the setup code from `lights pairing-code`. It is eight digits, printed
like `123-45-678`. Home warns that the accessory is not certified; add it
anyway. Until you have paired, `lights doctor` fails its `homekit-txt` check
with "not paired".

With an imported identity there is nothing to do. Your Apple devices find the
bridge and reconnect by themselves. `lights doctor` should show `homekit-txt`
as paired, and verified connections under `homekit-listener` shortly after.

## 8. Day to day

| Command | Does |
|---|---|
| `lights status` | Shows every light's state and address |
| `lights set reading-lamp on 40% 2700K` | Changes one light; also `off`, `hue=<0-359>`, `sat=<0-100>` |
| `lights doctor` | Runs the health checks |
| `lights restart` | Restarts the daemon; it is back within about 10 s. Use it after editing `home.json` or `secrets.json` |
| `lights mode [standby\|drivers\|bridge]` | Prints the mode, or sets it and restarts the daemon |
| `lights pairing-code` | Shows the setup code and whether the bridge is paired |
| `lights wiz-probe <ip>` | Asks one WiZ bulb for its state, bypassing the daemon |

Add `--json` for machine-readable output. `lights help` lists everything.

After you edit `home.json`, run `lights restart` and then look at the `home`
line in `lights doctor`. If the file has a mistake, the daemon falls back to
`standby` and every light stops responding until you fix it and restart again.

The log is at `/Library/Logs/lights/lights.log`; follow it with `tail -f`.

To update, pull, run `scripts/build-mac` and then `sudo scripts/deploy`. That
swaps in the new binary, keeps the old one beside it as `lights.previous`, and
restarts the daemon. If an update changes the LaunchDaemon itself (where the
log goes, say), run `sudo scripts/install` again instead, with
`lights mode drivers` before it and `lights mode bridge` after.

To remove lights, run `sudo scripts/uninstall`. It removes the daemon and the
binary but leaves your state and logs, and Home shows the lights as
"No Response" until you install again. To remove everything, also remove the
bridge in the Home app and delete what is left:

```sh
rm -r ~/Library/Application\ Support/lights
sudo rm -r /Library/Logs/lights
```

Back up `hap.json`, and treat the copy as a secret. It is the only place the
pairing is kept. If you lose it you have to pair again and rebuild your rooms
and scenes.

## 9. Troubleshooting

Start with `lights doctor`. Every check has a name and says what is wrong when
it fails, and every light has a line with its address and a note. If the
daemon does not answer at all, see whether it is running, then read the log:

```sh
launchctl print system/local.lights | grep -E 'state|pid|last exit'
```

### A bulb is not found

First check `device.mac` (WiZ) or `device.device_id` (Tuya) in `home.json`,
and that the bulb's address is inside `bridge.lan`. Then turn the bulb off
and on at the switch. WiZ bulbs sometimes drop off Wi-Fi or stop answering
until you do, and the daemon finds the bulb again by itself afterwards, at
whatever address it comes back with.

If that doesn't help:

- **A WiZ bulb on a network larger than a /24.** Move it into the same /24 as
  the Mac, for example with a DHCP reservation on your router.
- **A Tuya bulb that never gets an address.** It may speak a different
  protocol version. Check with `~/tinytuya/bin/python -m tinytuya scan`; only 3.5 works.
- **A Tuya bulb with a note about a missing local key.** `secrets.json` has no
  entry for its `device_id`. Add one and run `lights restart`.
- **A Tuya bulb that connects and drops over and over.** Something else may
  be holding its one local connection. Stop that.

### A bulb went offline after the Mac's Wi-Fi restarted

macOS can lose track of some 2.4 GHz bulbs when its Wi-Fi restarts. `arp -an`
then shows the bulb's address as `(incomplete)`, and the light's note in
`lights doctor` says sending failed with "Host is down".

The daemon fixes this itself, using the light's `mac` from `home.json`; give
it a couple of minutes. If the light stays offline, the `mac` is the first
thing to check, for Tuya lights as well. If the log says the address
`is held by` a different MAC, then either the `mac` is wrong or another device
has taken that address, and the daemon leaves it alone.

You can also set the entry by hand, with the bulb's address and MAC:

```sh
sudo arp -d 192.0.2.20
sudo arp -s 192.0.2.20 02:00:00:00:00:01 temp
```

### "No Response" in Home

- **Every light, on every device.** The daemon is not running or not in
  `bridge` mode, the Mac is asleep, the Mac has no address on the home network
  (the `lan-address` check), or the `bonjour` check is failing.
- **Every light on iPhones and iPads, while the Home app on the Mac works.**
  The phones cannot find the bridge. Some Wi-Fi routers stop passing the
  phones' searches on to the Mac after a while. The daemon works against this
  once a minute; if the log says
  `could not keep this Mac subscribed to Bonjour`, the rest of that line gives
  the reason. Turning the Mac's Wi-Fi off and on brings the lights back until
  the router forgets again.
- **One device, on another network.** A phone on a guest network or a VPN is
  outside `bridge.lan`, and `lights doctor` shows a rising "refused" count
  under `homekit-listener` when it tries to connect. Put the device on the
  home network, or correct `bridge.lan`.
- **One light.** That bulb is offline. Read its line in `lights doctor` and
  the sections above.
- **Wrong or missing lights after an import.** The old bridge is still
  running, or `c#` is not above the value it advertised (step 5).

### A probe from your shell times out

macOS blocks local-network traffic from programs you start in a terminal, so
`lights wiz-probe` can time out when the bulb is fine. The daemon is not
affected. Apple's own `nc` is not blocked either, so you can ask a WiZ bulb
directly:

```sh
printf '{"method":"getPilot","params":{}}' | nc -u -w2 192.0.2.20 38899
```
