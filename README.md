# lights

`lights` puts WiZ and Tuya bulbs into Apple Home without Home Assistant. It is
a single Rust program that runs in the background on an Apple Silicon Mac. In
the Home app you get one bridge with a light for each bulb, and each light can
be switched, dimmed and set to a colour or a shade of white.

Once it is set up, everything happens on your own network, with no cloud
service in between. You identify a bulb by its MAC address (WiZ) or device id
(Tuya) and `lights` finds it, so there are no IP addresses to configure and
nothing breaks when your router hands out new ones.

If you are moving off Home Assistant's HomeKit Bridge, `lights import-ha` takes
over its pairing, and the Home app keeps your rooms, names and scenes.
Otherwise `lights init` starts a new bridge that you pair from scratch.

## What you need

- **Bulbs.** WiZ RGBW tunable bulbs, or Tuya RGB+CCT bulbs (colour plus
  tunable white) that speak local protocol 3.5. Tuya bulbs on other protocol
  versions won't work.
- **A Mac.** Apple Silicon, macOS 14 or later, on the same network as the
  bulbs, and awake all the time. The lights stop responding in Home whenever
  it sleeps.
- **Build tools.** There is no download; you build it on that Mac with Rust,
  the Xcode command-line tools and `cargo-deny`.
- **An admin password.** `lights` is installed with `sudo` and runs as root.
  [SECURITY.md](SECURITY.md) explains why and what keeps that contained.

## Before you commit to it

Tuya bulbs cost you some setup. Each one needs a device id and a local key,
and getting those means creating a cloud project on the Tuya IoT Platform and
linking it to your Smart Life or Tuya app account. You do it once, and after
that nothing goes through Tuya. If you are importing from Home Assistant,
`lights import-ha` takes the keys from there instead.

`lights` only talks to devices on one network, your home network, which you
name in its configuration. A phone or a bulb on a guest Wi-Fi or a second
subnet is ignored.

As with any HomeKit accessory, controlling the lights away from home and
running automations need a home hub: an Apple TV or a HomePod.

The pairing with Apple Home lives in one file, and nothing backs it up for
you. Lose it and you pair again and rebuild your rooms and scenes, so keep a
copy somewhere safe.

## On the command line

The same program is a small command-line tool, meant for scripts and AI
agents as much as for you.

```
lights status                          every light: power, brightness, colour, address
lights set reading-lamp on 40% 2700K   change one light
lights doctor                          health checks; exits 1 if any fails
```

Most commands take `--json` for machine-readable output, and `lights help`
lists the rest. Once installed, the program is at
`/usr/local/libexec/lights/lights`, which is the path to give a script.
There is no web UI. You describe your home in one JSON file that lives
outside the repository; [`deploy/home.example.json`](deploy/home.example.json)
shows what it looks like.

## Where to go next

Start with the [setup guide](docs/setup.md). It goes from a fresh checkout to
bulbs in Apple Home, and has the troubleshooting.

[SECURITY.md](SECURITY.md) covers what `lights` exposes on your network, how
that is protected, and the risks that remain.

The rest is for changing the code. [ARCHITECTURE.md](ARCHITECTURE.md) explains
how it works and why. [AGENTS.md](AGENTS.md) holds the rules for changing it
(`CLAUDE.md` is a symlink to it). The code is written by AI coding agents
under those rules. The same rules apply to people. The notes in
[docs/research/](docs/research/) record what was learned about HomeKit,
Bonjour, WiZ and Tuya along the way, and how the build works.
