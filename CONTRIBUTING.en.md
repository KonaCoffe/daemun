[한국어](CONTRIBUTING.md) | **English**

# Contributing to Daemun

Bug reports, doc fixes and ideas are all welcome. Please write issues and PRs in Korean.

## Before you start

- Unless the change is small, open an issue first to agree on its shape.
- Current behavior is described in [docs/DESIGN.en.md](docs/DESIGN.en.md). If you change behavior on purpose, update that document too.
- The web console's colors, fonts and illustrations follow [design/README.en.md](design/README.en.md).
- Report security issues privately, not in a public issue ([SECURITY.md](SECURITY.md)).
- Instructions read by coding agents live in [AGENTS.md](AGENTS.md). `CLAUDE.md` only loads that file, so edit the instructions in AGENTS.md.

## Development environment

You need Rust 1.89 or later and Node.js. You can develop on Windows, Linux or macOS. Build the web console first, because the release build embeds it in the executable.

```powershell
cd web; npm ci; npm run build; cd ..
cargo run -p daemun -- --data-dir $env:TEMP\daemun-dev run --port 2299
```

Before opening a PR, run the checks CI runs yourself.

```powershell
cd web; npm run check; npm run build; npm run licenses > $null; cd ..
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

CI runs the same checks on Windows, Ubuntu and macOS and also builds the Docker image. Tests that exercise the home jail with directory junctions (`mklink /J`) and
`.lnk` shortcuts run only on Windows; the symbolic link escape tests run on Unix.
Platform differences are in [docs/DESIGN.en.md §25](docs/DESIGN.en.md). If you change Windows-only code,
change its Unix counterpart (the `#[cfg(unix)]` module) too.

## Please keep to these

- Respect the crate dependency direction. `daemun-core` depends on no other crate and has no network code.
  `daemun-server` depends on core, `daemun-web` on core and server, and the executables `daemun` and `daemun-agent` on the crates
  below them.
- Every path sent by a client goes through `Vfs::resolve` before it reaches the disk. Don't add file operations that skip it,
  and if you think of a new way to escape, add a test.
- Passwords are never taken as command arguments. Use a prompt or `--password-stdin`.
- Shell and `exec` are open only to accounts given the `shell` right, and the web terminal only to admins given the `terminal` right.
  `direct-tcpip` is accepted only to registered agents the account may use, and `tcpip-forward` only for a registered agent's own
  tunnel. All other forwarding is refused.

## Branches

- `develop`: ongoing development and the default branch. Pull requests go here.
- `feature/<name>`: one feature, branched from `develop` and merged back into it.
- `release`: release preparation. `develop` comes in with a pull request, and the version and release notes are finished here.
- `main`: what was released. `release` is merged with a pull request, then the commit on `main` gets a `vX.Y.Z` tag.

Fixes made on `release` also go to `develop` with a pull request. `main` and `release` change only through pull requests.

## PRs

- One topic per PR. Briefly describe what changes for users.
- All of the checks above must pass. CI checks PRs into `develop` on Ubuntu only, so check changes that touch Windows or macOS yourself; all three systems are checked on PRs into `release`.
- PRs from outside contributors run CI only after a maintainer approves.
- By contributing, you agree that your code is released under the [MIT License](LICENSE).
