# lights

`lights` puts WiZ and Tuya bulbs into Apple Home without Home Assistant. It is
one Rust binary that runs as a LaunchDaemon on an Apple Silicon Mac and presents
the bulbs as a single HomeKit bridge. In Apple Home each bulb is a light with
on/off, brightness, colour and colour temperature. The same binary is a small
command-line interface, meant for scripts and AI agents.

It talks to the bulbs over your own network, with no cloud service involved.
Bulbs are found by MAC address (WiZ) or device id (Tuya), so you configure no IP
addresses and nothing breaks when the router hands out new ones.

If you already run Home Assistant's HomeKit Bridge, `lights import-ha` adopts
its identity and pairings, so Apple Home keeps its rooms and scenes.
`lights init` starts with a fresh identity instead.

## What you need

- WiZ RGBW tunable bulbs, or Tuya RGB+CCT bulbs that speak local protocol 3.5.
  The bridge ignores broadcasts from other Tuya protocol versions, so such a
  bulb never gets an address. Each Tuya bulb also needs its device id and local
  key, which come from your Tuya account; the setup guide says how.
- An Apple Silicon Mac on the same IPv4 network as the bulbs. The binary is
  built for macOS 14 or later and has been used only on macOS 27. The Mac must
  stay awake, because the bridge does not answer while it sleeps.
- Rust (through rustup), the Xcode command-line tools and cargo-deny on that
  Mac, because you build the binary yourself. The build audits the
  dependencies first, and the audit fetches the RustSec advisory database from
  github.com. The setup guide gives the commands.
- An admin password. The daemon runs as root, because macOS drops local-network
  traffic from a service that runs as an ordinary user.

## Limits

- You name one IPv4 network in the configuration, and the daemon takes traffic
  only from addresses on it. A controller or bulb anywhere else is ignored.
- On a network larger than a /24, a WiZ bulb outside the /24 that holds the
  Mac's address may not be found.
- As with any HomeKit accessory, automations and control from outside the home
  network need a home hub (an Apple TV or HomePod). The bridge has not been
  tried with one.
- Nothing backs up the bridge identity. Losing the file that holds it means
  pairing Apple Home again, so keep your own copy.

## Using it

```
lights status                        every light: power, brightness, colour, address
lights set reading-lamp on 40% 2700K change one light
lights doctor                        health checks (exit 1 if any fails)
```

`--json` gives machine-readable output, and `lights help` lists every command.
There is no web UI. Your home is described in one JSON file that you write and
keep outside the repository; `deploy/home.example.json` shows the format.

## Where to go next

- [Setup guide](docs/setup.md): every step from an empty checkout to bulbs in
  Apple Home, and what to do when something goes wrong.
- [Security](SECURITY.md): what the daemon exposes on your network, how it is
  protected, and the risks that remain.
- [Architecture](ARCHITECTURE.md): how it works and why, for anyone changing
  the code. The codebase is eight small crates with `unsafe` confined to one
  module. Parsers are tested against a reference implementation where one
  exists, and the ones that face the network are fuzzed.
- [Rules for changing the code](AGENTS.md) (`CLAUDE.md` is a symlink to it).
  The code is written by AI coding agents under these rules, which apply to
  people who change it too.
- [Research notes](docs/research/): what was learned about HomeKit, Bonjour,
  WiZ and Tuya, and how the build works.
