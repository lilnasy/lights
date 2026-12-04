# Building, checking and deploying `lights`

This is for working on `scripts/`, `deny.toml`, `fuzz/` and the build
configuration. If you only want to install the bridge, the
[setup guide](../setup.md) is the place to start.

## What to install

You need Rust through rustup and the Xcode command-line tools
(`xcode-select --install`). `rust-toolchain.toml` pins Rust 1.100.0 with clippy,
rustfmt and the `aarch64-apple-darwin` target, and rustup fetches all of that
the first time you run cargo in the repository.

Beyond that, each script wants a tool or two of its own:

| Script | Needs | Install |
|---|---|---|
| `scripts/build-mac` | `cargo-deny` | `cargo install cargo-deny --locked` |
| `scripts/check` | `rust-code-analysis-cli`, `jq` | `cargo install rust-code-analysis-cli`; jq ships with macOS from 15 on, and the build targets 14.0, so on 14 install it yourself |
| `scripts/fuzz` | Rust nightly, `cargo-fuzz`, `jq` | `rustup toolchain install nightly --profile minimal`<br>`cargo +nightly install cargo-fuzz --locked` |

The scripts run under `/bin/bash`, which on macOS is bash 3.2, so keep newer
bash features out of them. `bash -n <script>` catches syntax errors.

## The gate: `scripts/check`

```sh
scripts/check              # the whole workspace
scripts/check -p <crate>   # one crate, for example lights-wiz
```

It runs rustfmt, clippy with every warning an error, the tests and then
`scripts/complexity`, stopping at the first failure. The budgets it holds code
to are listed in `AGENTS.md`. They are enforced in two places: clippy handles
function length, argument count, nesting and cognitive complexity, with the
thresholds in `clippy.toml`, while `scripts/complexity` uses rust-code-analysis
for cyclomatic complexity and file length, which clippy does not measure. It
also prints each crate's five most complex functions.

The gate covers the crates only. It does not look at `scripts/` or `fuzz/`, and
it does not audit dependencies; the build does that.

## Building: `scripts/build-mac`

`scripts/build-mac` takes no arguments and writes a release binary for Apple
Silicon to `dist/lights`, built with a deployment target of macOS 14.0.

Before it compiles anything it runs the dependency audit:

```sh
cargo deny --locked check advisories sources
```

`deny.toml` is the policy. It covers those of the dependency rules in
[SECURITY.md](../../SECURITY.md) that a tool can check: any RustSec advisory,
unmaintained or unsound crate, or yanked version fails the build, and so does a
crate from anywhere but crates.io. cargo-deny downloads the advisory database
from GitHub, so the build needs a network connection.

When an advisory fails the build, upgrade the crate. The repository's cargo
config refuses any version published in the last 7 days
(`.cargo/config.toml`), so a fresh fix may not be installable yet. If you cannot
upgrade, an advisory can be ignored, but only with the orchestrator's approval
(`AGENTS.md` says who that is), and only by an entry under `ignore` in
`deny.toml`:

```toml
{ id = "RUSTSEC-YYYY-NNNN", reason = "..." }
```

Put in the reason, or a comment above the entry, why the advisory does not
apply here and when to come back to it.

After the build the script signs the binary again. The release profile strips
symbols, and stripping can break the ad-hoc signature the linker applied, so
the script copies the binary out of `target/`, signs it with `codesign` under
the identifier `local.lights`, and checks the signature before it replaces
`dist/lights`. `scripts/deploy` checks that signature again and refuses a
binary that fails, so a binary you copied into `dist/` by hand needs signing
the same way.

## Fuzzing: `scripts/fuzz`

```sh
scripts/fuzz [target[,target...]|all] [seconds]   # default: all, 600 s each
FUZZ_JOBS=3 scripts/fuzz http,cipher 600          # parallel jobs per target, default 3
```

The fuzz targets cover the parsers that another device on the home network can
feed without being trusted: HomeKit's HTTP, pairing and session layers, and the
WiZ and Tuya protocols. They run under cargo-fuzz and libFuzzer, one target
after another, and the comment at the top of each file in `fuzz/fuzz_targets/`
gives that target's input format and what it checks.

`fuzz/` is a separate cargo workspace with its own lockfile, so the main
workspace, the gate and the audit never see it. The parsers it exercises are
private, and the crates expose them through `fuzzing` modules that are compiled
only when cargo-fuzz builds them. Treat those modules as part of the harness;
nothing else should depend on them.

Much of the interesting code sits behind pairing, which random bytes never get
past. So the harness in `fuzz/src/` plays a HomeKit controller: it
completes each pairing step the way an iPhone would, and the fuzzer's input
goes to whatever comes after. One limit follows from this. Pair-setup locks
after 100 wrong proofs until the process restarts, so within one process the
`pair_setup` target stops reaching anything new after that point.

Any panic counts as a finding. So the harness must never panic on its own
account; its only panics are assertions about the code under test.

Builds are optimised, with debug assertions and overflow checks on. Most
targets run under AddressSanitizer. The four pairing-crypto targets
(`pair_setup`, `pair_setup_m5`, `pair_verify` and `cipher`) do not: it slows
them about six-fold, and the code they reach in this repository is all safe
Rust. They build into `fuzz/target/nosan`, so going back and forth between the
two kinds doesn't rebuild everything.

Each target keeps its files in `fuzz/runs/<target>/`, which is gitignored:

| Path | Holds |
|---|---|
| `corpus/` | The corpus, kept and extended from run to run |
| `artifacts/` | Inputs that crashed, timed out or ran out of memory |
| `seeds/` | Seeds, rebuilt on every run by `fuzz/seeds.sh` from the test vectors the crates already use |
| `log` | libFuzzer's output from the last run |

A run does not stop at the first crash. It saves the input and carries on for
the full time, then prints a `==` line for the target and the names of its
artifacts. An empty list means nothing was found only if the `==` line shows an
`exec/s` figure. If it doesn't, the target never ran, and `log` says why.

To reproduce a finding, from the repository root:

```sh
cargo +nightly fuzz run -O -a <target> fuzz/runs/<target>/artifacts/<artifact>
```

For the four targets without AddressSanitizer, use their build directory too:

```sh
CARGO_TARGET_DIR=$PWD/fuzz/target/nosan cargo +nightly fuzz run -O -a -s none <target> fuzz/runs/<target>/artifacts/<artifact>
```

A new target is a file in `fuzz/fuzz_targets/`, a `[[bin]]` for it in
`fuzz/Cargo.toml` and a case in `fuzz/seeds.sh`, which stops the run for a
target it has no seeds for. In `scripts/fuzz`, add it to the no-sanitizer list
if it belongs there, and give it a `max_len` if its inputs can exceed the
default 4096 bytes.

## Install, deploy, uninstall

```sh
sudo scripts/install     # once: the LaunchDaemon, its log and the binary
sudo scripts/deploy      # after each build: swap the binary and restart
sudo scripts/uninstall   # remove the daemon and the binary
```

All three run as root, and one rule governs any change to them: a program
running as the user must never be able to make root run, or write to, a file of
its choosing without someone typing the administrator's password. The scripts
do take `dist/lights` and the plist template from your working tree, but only
at the moment you run them with `sudo`. What they leave behind for root to use
afterwards is out of the user's reach: the binary is in
`/usr/local/libexec/lights/` and the log in `/Library/Logs/lights/`, both
directories only root can change. The same has to hold for the directories
above the binary, so `deploy` refuses unless `/usr/local` and
`/usr/local/libexec` are real directories that root owns and only root can
write to. [SECURITY.md](../../SECURITY.md) explains the log in detail.

The daemon's state is the user's, and stays in the user's home. The scripts find
that home from whoever ran `sudo` and write it into the plist as `HOME`, which
is why `install` and `deploy` refuse to run from a root login. `install` looks
for `hap.json` and `home.json` in `~/Library/Application Support/lights` and
ignores `LIGHTS_HOME`.

`install` runs its own checks before it changes anything, and is safe to run
again. It refuses while the mode is `bridge`, so that installing never puts a
second bridge on the network before you mean it to; the way out is
`lights mode drivers`, run as the user. It also refuses if another LaunchDaemon
already runs the same binary. It calls `deploy` to put the binary in place.

`deploy` copies `dist/lights` next to the installed binary, checks its
signature and renames it into place, so launchd can never start a half-written
file. The previous binary stays beside it as `lights.previous`. To restart, it
asks the running daemon to exit (`lights restart`, sent as the user, because
the control socket is the user's) and lets launchd start the new binary, which
can take up to 10 seconds. Only if the daemon does not answer does it have
launchd kill and restart it.

`uninstall` removes the daemon, its plist, both binaries and `/var/run/lights`,
where the daemon keeps its control socket, and leaves the state and the logs
alone. That includes the mode file, so on a bridge that was
in use it still says `bridge`: reinstalling takes a `dist/lights` and
`lights mode drivers` first.
