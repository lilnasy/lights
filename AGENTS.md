# Rules for working on lights

`lights` is a Rust HomeKit bridge for WiZ and Tuya bulbs on macOS (Apple
Silicon). It is developed by AI coding agents, often several at once, each with
finite context and no memory of earlier sessions. The rules below exist so that
a file can be understood and changed without reading the rest of the program.
They apply to people who change the code too.

Before you start, read in this order:

1. `ARCHITECTURE.md`.
2. Your crate.
3. The note in `docs/research/` that your crate's `lib.rs` names, if it names
   one.

## Ownership

- Work inside the crate you were assigned.
- The orchestrator is whoever assigned your task, either the coordinating agent
  or a maintainer. Where a rule says approval, ask the orchestrator and wait
  for the answer.
- Other crates' public contracts are fixed. A crate's contract is the
  `PUBLIC CONTRACT` block in its module docs: `lib.rs` in most crates;
  `home.rs`, `hub.rs` and `homekit.rs` in `lights-core`. Changing one needs
  approval.
- `crates/domain` and the home schema (`crates/core/src/home.rs`,
  `crates/core/src/home/`, `deploy/home.example.json`) are owned by the
  orchestrator. If one of them needs to change, ask.
- A new dependency needs approval. Declare it once, in the root `Cargo.toml`
  under `[workspace.dependencies]`, with a comment saying why it is needed.
- Cargo refuses crate versions published less than 7 days ago
  (`.cargo/config.toml`). Don't work around the delay, because this program
  holds a HomeKit bridge's private key.
- READMEs, architecture notes and research notes are each written by a
  separate writing session that is given the facts and the audience. Don't
  improvise them during a code task. Supply verified facts to that session
  instead.

## Shape of the code

- Use domain types at module boundaries (`Brightness`, `Kelvin`, `LightState`,
  `Mac`) in place of raw integers, tuples or byte vectors. Parse wire formats
  into types at the edge.
- Make invalid states unrepresentable: constructors validate, and validated
  types keep their fields private.
- One concern per module. Past about 300 lines, consider splitting.
- Keep pure logic (parsing, encoding, mapping, state machines) apart from I/O,
  so it is unit-tested without sockets.
- Outside tests, return errors; don't use `unwrap`, `expect`, `panic!` or slice
  indexing. When the daemon crashes, the lights stop working.
- `unsafe` appears only in `crates/bonjour/src/ffi/`, and every `unsafe` block
  carries a `// SAFETY:` comment.
- Every public item has a doc comment in domain terms. Comments give the
  reason for the code and leave the code to say what it does.
- `scripts/check` enforces these budgets:

  | Limit | Value |
  |---|---|
  | Cyclomatic complexity per function | ≤ 10 |
  | Cognitive complexity per function | ≤ 12 |
  | Lines per function | ≤ 50 |
  | Arguments per function | ≤ 5 |
  | Nesting depth | ≤ 4 |
  | Lines per source file | ≤ 500 |

  When you hit a budget, restructure the code. Don't use `#[allow]` to get past
  one.

## Tests

- Test every parser and encoder against vectors from the reference
  implementation. Agreement with the code's own output is not enough. The
  references are Home Assistant (colour, HomeKit mapping), pyhap, pywizlight,
  tinytuya, tuya_local (Tuya data points) and python-zeroconf (TXT encoding).
- Where there is no reference implementation, test against captures of the
  real system, with personal data replaced, or against a specification's own
  examples. Two tests already work this way: the IGMP report is the macOS
  kernel's own report, captured, and the `arp` parser is tested against line
  shapes that macOS's `/usr/sbin/arp` prints.
- Existing fixtures are the `*_vectors.json` files beside the code,
  `crates/hap-pairing/testdata/` and `crates/core/testdata/`.
- Record the provenance of every fixture you add (library, version, how the
  values were produced), either in a `provenance` field or in the doc comment
  of the test that loads it.
- Generating new vectors means running the reference Python libraries.
- Tests send nothing to real bulbs or to a real HomeKit bridge.
- Tests and fixtures hold no real secrets and no one's real device ids. Use
  the fictional example home, `deploy/home.example.json`, which tests reach as
  `crate::example` in `crates/lights`.

## Personal data

- Never commit an operator's `home.json`, `hap.json` or `secrets.json`, or any
  real MAC address, device id, IP address, username or host name. This covers
  code, comments, fixtures, docs and commit messages.
- Facts about one machine go in gitignored files or in the state directory
  (`$LIGHTS_HOME` if set, else `~/Library/Application Support/lights/`), and
  stay out of every committed file. What is installed on a particular machine,
  the names and addresses of machines and networks, and the quirks of one
  network are facts of this kind.
- Notes for agents about the local machine belong in `CLAUDE.local.md` at the
  repository root, which is gitignored and which Claude Code loads
  automatically.
- In examples use documentation values: `192.0.2.0/24` addresses,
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

- A binary started from a non-root shell on the Mac cannot reach the LAN,
  because macOS Local Network privacy blocks it. For a read-only probe use
  Apple's own `nc`:
  `printf '{"method":"getPilot","params":{}}' | nc -u -w2 <ip> 38899`
- `sudo scripts/deploy` installs a new build and needs an administrator's
  password, which an agent cannot type. Prepare everything first, then ask a
  person to run it, once.

## Work outside a crate

Some tasks touch `scripts/`, `fuzz/` or `deny.toml`. The quality gate does not
cover these, so what follows is guidance, and your final report should say what
you checked and how.

The scripts in `scripts/` must work under bash 3.2, the `/bin/bash` that macOS
ships. `bash -n <script>` catches syntax errors.

`install`, `deploy` and `uninstall` run as root. Nothing the user can write
should make root run, or write to, a file of the user's choosing. The location
of the log is an example of this, and `SECURITY.md` gives the reasoning.

`fuzz/` is its own cargo workspace with its own lockfile.
`scripts/fuzz` builds and runs it.

`deny.toml` is the dependency audit's policy. An ignored advisory carries its
reason and when to revisit it, as the existing entry does.

## Done means

- `scripts/check -p <your crate>` passes with zero warnings.
- The public contract is unchanged, or the change was approved.
- Your final report lists what you built, where the test vectors came from,
  anything you are unsure of, and the complexity report's top five functions.
