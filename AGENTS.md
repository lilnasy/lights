# Working on lights

`lights` is a Rust HomeKit bridge for WiZ and Tuya bulbs that runs on an Apple
Silicon Mac. Most of the work on it is done by AI coding agents, often several
at once, each on one crate, with limited context and no memory of earlier
sessions. The code is arranged so you can understand and change one file
without reading the rest of the program, and these rules are what keep it that
way. They apply just the same if you are a person.

Before you start, read these in order:

1. `ARCHITECTURE.md`.
2. Your crate.
3. The note in `docs/research/` that your crate's `lib.rs` names, if it names
   one.

## Ownership

Stay inside the crate you were assigned. The orchestrator is whoever gave you
the task. Where something below needs approval, ask the orchestrator and wait
for the answer. If you can't get one, stop and report the question; don't
guess.

- **Public contracts are fixed, your own crate's included.** A crate's
  contract is the `PUBLIC CONTRACT` block in its module docs: `lib.rs` in most
  crates, and `home.rs`, `hub.rs` and `homekit.rs` in `lights-core`. Changing
  one needs approval.
- **The orchestrator owns `crates/domain` and the home schema**
  (`crates/core/src/home.rs`, `crates/core/src/home/`,
  `deploy/home.example.json`). Use them freely from any crate, but change
  them only with approval.
- **A new dependency needs approval.** Declare it once, in the root
  `Cargo.toml` under `[workspace.dependencies]`, with a comment saying why it
  is needed.
- **Cargo refuses crate versions published less than 7 days ago**
  (`.cargo/config.toml`). Don't work around the delay: this program holds a
  HomeKit bridge's private key.
- **Don't write docs during a code task.** READMEs, architecture notes and
  research notes are each written in a separate writing session that is given
  the facts and the audience. If a doc needs to change, hand that session the
  facts you verified.

## Shape of the code

- Pass domain types across module boundaries (`Brightness`, `Kelvin`,
  `LightState`, `Mac`), not raw integers, tuples or byte vectors. Parse wire
  formats into types at the edge.
- Make invalid states unrepresentable. Constructors validate, and a validated
  type keeps its fields private.
- One concern per module. Past about 300 lines, think about splitting.
- Keep pure logic (parsing, encoding, mapping, state machines) apart from I/O
  so it can be unit-tested without sockets.
- Outside tests, return errors. No `unwrap`, `expect`, `panic!` or slice
  indexing: if the daemon crashes, the lights stop working.
- `unsafe` lives only in `crates/bonjour/src/ffi/`, and every `unsafe` block
  has a `// SAFETY:` comment.
- Every public item gets a doc comment written in domain terms. Comments say
  why the code is the way it is; the code already says what it does.

`scripts/check` enforces these budgets:

| Limit | Value |
|---|---|
| Cyclomatic complexity per function | ≤ 10 |
| Cognitive complexity per function | ≤ 12 |
| Lines per function | ≤ 50 |
| Arguments per function | ≤ 5 |
| Nesting depth | ≤ 4 |
| Lines per source file | ≤ 500 |

When you hit one, restructure the code. Don't reach for `#[allow]`.

## Tests

A parser or encoder that only agrees with its own output hasn't been tested.
Test each one against vectors from the reference implementation: Home
Assistant (colour, HomeKit mapping), pyhap, pywizlight, tinytuya, tuya_local
(Tuya data points) and python-zeroconf (TXT encoding). New vectors come
from running the reference library; record their provenance with them.

Where there is no reference implementation, use captures of the real system
with the personal data replaced, or the examples in a specification. Two tests
already work this way: the IGMP report is compared with a captured report from
the macOS kernel, and the `arp` parser is fed lines in the formats macOS's
`/usr/sbin/arp` prints.

- Existing fixtures are the `*_vectors.json` files beside the code,
  `crates/hap-pairing/testdata/` and `crates/core/testdata/`.
- Record where every fixture you add came from (library, version, how the
  values were produced), in a `provenance` field or in the doc comment of the
  test that loads it.
- Tests send nothing to real bulbs or to a real HomeKit bridge.
- Tests and fixtures hold no real secrets and nobody's real device ids. Use
  the fictional example home, `deploy/home.example.json`, which tests in
  `crates/lights` reach as `crate::example`.

## Personal data

- Never commit anyone's `home.json`, `hap.json` or `secrets.json`, or any real
  MAC address, device id, IP address, username or host name. That covers code,
  comments, fixtures, docs and commit messages.
- Facts about one machine stay out of every committed file: what is installed
  on it, the names and addresses of machines and networks, the quirks of one
  network. They go in gitignored files or in the state directory
  (`$LIGHTS_HOME` if set, else `~/Library/Application Support/lights/`).
- Notes for agents about the local machine go in `CLAUDE.local.md` at the
  repository root. It is gitignored, and Claude Code loads it automatically.
- Examples use documentation values: `192.0.2.0/24` addresses,
  locally-administered MACs such as `02:00:00:00:00:01`, and `example-...`
  names.

## Running things

Run cargo and the scripts from the repository root, in the working tree. Build
output goes to `target/`.

```
scripts/check -p <crate>    # the gate: rustfmt check, clippy with every lint an error, tests, complexity budget
scripts/check               # the same for the whole workspace
cargo fmt -p <crate>        # format one crate
cargo test -p <crate>       # one crate's tests
```

`<crate>` is the package name, for example `lights-wiz`.

macOS Local Network privacy stops a binary you start from a non-root shell
from sending UDP on the LAN or registering Bonjour services (inbound TCP still
works), and it does so silently. If you need a read-only look at a bulb, use
Apple's own `nc`, with the bulb's address in place of `192.0.2.20`:

```
printf '{"method":"getPilot","params":{}}' | nc -u -w2 192.0.2.20 38899
```

`sudo scripts/deploy` installs a new build. It needs an administrator's
password, which an agent cannot type. Run `scripts/build-mac` and have it
pass, then ask a person to run `sudo scripts/deploy`, once.

## Work outside a crate

Some tasks touch `scripts/`, `fuzz/` or `deny.toml`. The gate doesn't cover
these, so say in your final report what you checked and how. The gate itself
needs `rust-code-analysis-cli` and `jq`; `docs/research/build.md` lists every
tool the scripts use and how to install it.

- **`scripts/`** must work under bash 3.2, the `/bin/bash` that macOS ships.
  `bash -n <script>` catches syntax errors.
- **`install`, `deploy` and `uninstall` run as root.** A program running as
  the user must never be able to make root run, or write to, a file of its
  choosing without someone typing the administrator's password. Where the log
  lives is one example; `SECURITY.md` has the reasoning.
- **`fuzz/`** is its own cargo workspace with its own lockfile, so the gate
  doesn't compile the fuzz harnesses. `scripts/fuzz` builds and runs them. If
  you change code a fuzz target uses, check that `scripts/fuzz` still builds.
- **`deny.toml`** is the dependency audit's policy. An ignored advisory
  carries its reason and when to revisit it, as the existing entry does.

## Done means

- `scripts/check -p <your crate>` passes with zero warnings.
- The public contract is unchanged, or the change was approved.
- Your final report lists what you built, where the test vectors came from,
  anything you are unsure of, and the top five functions in the complexity
  report.
- It also names any statement in the docs that your change made untrue, so
  that doc's writing session can fix it.
