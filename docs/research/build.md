# Building, checking and deploying `lights`

Background for whoever maintains `scripts/`, `deny.toml`, `fuzz/` and the build
configuration. To install the project, follow the [setup guide](../setup.md).

## The tools

| Tool | Needed by | Notes |
|---|---|---|
| Rust, through rustup | Everything | `rust-toolchain.toml` pins 1.100.0 with clippy, rustfmt and the `aarch64-apple-darwin` target, and rustup installs them on first use |
| Xcode command-line tools | Building | `xcode-select --install`. They provide the linker and git |
| `cargo-deny` | `scripts/build-mac` | `cargo install cargo-deny --locked` |
| `rust-code-analysis-cli`, `jq` | `scripts/check` | `cargo install rust-code-analysis-cli`. jq ships with macOS (`/usr/bin/jq`) |
| Rust nightly, `cargo-fuzz` | `scripts/fuzz` | Commands are in the fuzzing section |

## The gate: `scripts/check`

```sh
scripts/check [-p crate]   # default: the whole workspace
```

Every change must pass it. It runs rustfmt, then clippy with every lint an
error, then the tests, then `scripts/complexity`, and stops at the first
failure. `AGENTS.md` lists the budgets it enforces.

Two tools share the budgets. Clippy enforces the size and complexity lints, with
thresholds in `clippy.toml`. `scripts/complexity` enforces cyclomatic complexity
and file length with rust-code-analysis, and prints each crate's five most
complex functions.

The gate does not run the dependency audit. `scripts/build-mac` does, so that
nothing ships with a known advisory.

## The dependency audit

[SECURITY.md](../../SECURITY.md) states the dependency policy, and `deny.toml`
encodes the part of it that cargo-deny checks. The audit has no script of its
own: `scripts/build-mac` runs `cargo deny --locked check advisories sources`
before it builds. cargo-deny fetches the RustSec advisory database from
github.com itself, so a build needs network access.

When the audit fails on an advisory, upgrade the crate if a fixed version is old
enough to pass the 7-day rule. Otherwise ask whether the advisory may be
ignored. Ignoring one takes the orchestrator's approval and an entry in
`deny.toml` with the advisory's id and a reason.

## Building and signing: `scripts/build-mac`

`scripts/build-mac` takes no arguments. It runs the audit, builds a release
binary for `aarch64-apple-darwin` with the deployment target macOS 14.0, and
writes `dist/lights`. An Intel Mac would need the `x86_64-apple-darwin` target,
which is untried.

The script signs the binary again after the build. The release profile in
`Cargo.toml` strips symbols, and stripping can break the ad-hoc signature the
linker applied. So the script copies the binary out of `target/`, signs it ad
hoc with `codesign` under the identifier `local.lights`, and verifies the
signature before replacing `dist/lights`.

## Fuzzing: `scripts/fuzz`

```sh
scripts/fuzz [target[,target...]|all] [seconds]   # default: all, 600 s each
```

The targets cover the parsers an untrusted peer on the home network can reach.
They run with cargo-fuzz and libFuzzer, one target after another. `FUZZ_JOBS`
sets how many parallel jobs each target gets; the default is 3. Install the
tools once:

```sh
rustup toolchain install nightly --profile minimal
cargo +nightly install cargo-fuzz --locked
```

`fuzz/` is its own workspace with its own lockfile, so the main workspace, its
gate and its audit never see it. Targets reach private parsers through `fuzzing`
modules in the crates under test. Those modules are compiled only when
cargo-fuzz builds them and are not part of any public contract. The harness
plays a HomeKit controller, so a target gets past each pairing step the way an
iPhone does and fuzzes what lies behind it.

Any panic is treated as a finding, so the harness may panic only on a broken
invariant of the code under test and must tolerate whatever input it is given.

AddressSanitizer is on for every target except the four pairing-crypto ones
(`pair_setup`, `pair_setup_m5`, `pair_verify`, `cipher`). It slows them about
six-fold, and the code of ours that they run is all safe Rust.

`pair_setup` cannot explore past 100 wrong proofs per process, because
pair-setup then locks until restart.

Each target keeps its files in `fuzz/runs/<target>/`, which is gitignored: the
corpus in `corpus`, crash inputs in `artifacts` and the last run's output in
`log`. They persist between runs. Seeds are rebuilt on every run from the test
vectors the crates already use.

After each target the script prints the artifact names; none means nothing was
found. To reproduce a crash, run this from the repository root:

```sh
cargo +nightly fuzz run -O -a [-s none] <target> fuzz/runs/<target>/artifacts/<artifact>
```

Use `-s none` for the four targets built without AddressSanitizer. The comment
at the top of each file in `fuzz/fuzz_targets/` gives the target's input format
and the properties it checks.

## Install, update, remove

`scripts/install`, `deploy` and `uninstall` run as root, from the user's own
shell with `sudo`. `install` and `deploy` need to know who the user is, so they
refuse a root login. An agent cannot type the password, so it prepares
everything and then asks the user to run the one command.

The constraint on all three is that nothing the user can write may make root
run, or write to, a file of the user's choosing. That is why the binary and the
log directory are root-owned; SECURITY.md explains the log. The daemon's state
still lives with the user, because the plist sets `HOME` to the home of the user
who ran `sudo`.

`install` refuses `bridge` mode, so installing never puts a second bridge on the
network. It also refuses if another LaunchDaemon already runs the same binary.
It checks everything before changing anything, and is safe to run again.

`deploy` refuses a binary whose signature does not verify. It swaps the binary
atomically, so launchd never starts a half-written file, and keeps the old one
as `lights.previous`. It restarts through the daemon (`lights restart`, as the
user) and falls back to launchd only if the daemon does not answer.

`uninstall` leaves state and logs in place.

To see whether the daemon is up:
`launchctl print system/local.lights | grep -E 'state|pid|last exit'`, then
`tail /Library/Logs/lights/lights.log`.

Measured footprint of the running daemon: about 4 MB resident memory, 1 thread,
and about 3.3 s of CPU in its first 66 minutes (2026-11-30).
