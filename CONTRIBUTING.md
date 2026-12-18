# Contributing to Daemun

Thanks for taking the time to help! Bug reports, docs fixes and ideas are all welcome.
한국어로 이슈나 PR을 써도 괜찮아요.

## Before you start

- For anything bigger than a small fix, open an issue first so we can agree on the shape of the change.
- The design and the plan live in [docs/DESIGN.md](docs/DESIGN.md). If your change makes Daemun behave
  differently on purpose, update it there too.
- Report security problems privately (see [SECURITY.md](SECURITY.md)), not in a public issue.

## Development setup

You need Windows and a stable Rust toolchain (1.89 or later).

```powershell
cargo run -p daemun -- --data-dir $env:TEMP\daemun-dev run --port 2299
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

Some tests create directory junctions with `cmd /C mklink /J` to check that the home jail holds, so the test suite
runs on Windows only. Junctions do not need administrator rights.

## Ground rules

- Keep the dependency direction: `daemun` → `daemun-server` → `daemun-core`. `daemun-core` has no networking.
- Every path a client sends goes through `Vfs::resolve` before it touches the disk. Don't add a file operation that
  skips it, and add a test for any new escape you think of.
- Never take a password as a command-line argument; use the prompt or `--password-stdin`.
- Shell, `exec` and forwarding stay refused unless the design says otherwise.

## Pull requests

- One topic per pull request, with a short description of what changes for the user.
- `cargo test`, `cargo clippy -D warnings` and `cargo fmt --check` should pass.
- By contributing you agree that your work is released under the [MIT License](LICENSE).
