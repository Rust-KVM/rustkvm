# CLAUDE.md

Guidance for AI coding agents working in this repository. [`AGENTS.md`](AGENTS.md) is the authoritative reference for the module tree, conventions and gotchas; read it before non-trivial work, and update it (not this file) when the module tree or build invariants change.

## Build

The device binary cross-compiles only (aarch64, `stage2` toolchain from `rust-toolchain.toml`, `-Z build-std=std,panic_abort` because release sets `panic = "abort"`). The app embeds `crates/rkvm-web/dist/`, so the frontend is built first.

- **Device builds and firmware images are made only on the maintainer's WSL2 host, never in the cloud.** Use the devkit container:
  ```bash
  scripts/devkit.sh run scripts/build-app.sh        # trunk + binary -> out/app/rustkvm_app-aarch64-unknown-linux-gnu
  scripts/devkit.sh firmware patch build collect    # Buildroot image -> out/firmware/
  ```
  In a git worktree pass `GIT_REVISION=<sha> GIT_BRANCH=<name>` through `devkit.sh run env ...`, otherwise the version reports `unknown`.
- **Anywhere (cloud included)**, the CI gate, with a stub `crates/rkvm-web/dist/index.html`:
  ```bash
  cargo +nightly fmt --all
  cargo +nightly clippy --workspace --release --all-targets -- -D warnings
  cargo +nightly test --workspace
  cargo deny check
  ```
  `crates/rkvm-web` is a separate crate with its own `Cargo.lock`; its CI is `.github/workflows/web.yml`.

## Deploy and verify on the device

Device: NanoPC-T6 (RK3588), `ssh root@192.168.1.6` (eth1; eth0 is 192.168.1.2 by DHCP). Busybox shell, no `pkill`.

1. `/etc/init.d/S99rustkvm stop` (stops the supervisor, SIGTERM, waits for a clean exit).
2. Copy the binary to `/userdata/rustkvm/bin/rustkvm_app` (write to a `.new` file, then `mv`).
3. `/etc/init.d/S99rustkvm start`.
4. Check `/userdata/rustkvm/log/rustkvm_app.log` (stdout/panics in `rustkvm_app.out`) and the web UI at `http://192.168.1.6/`.

`./dev_deploy.sh -r <ip>` does all four from a host that can build and reach the device. Jump-host topology and caveats: [`docs/hardware-test-loop.md`](docs/hardware-test-loop.md).

**Watchdog**: the app arms a hardware watchdog. Never `kill -9`, `killall -9` or `fuser -k` it (the device reboots); always go through `S99rustkvm stop`. `/userdata/rustkvm/config.toml` uses `deny_unknown_fields`: back it up before editing.

## Code rules

- No `#[allow(...)]` or other lint suppressions; fix the code.
- No `unwrap()`/`expect()` in production paths; `anyhow::Result` and `?`.
- Never `.to_vec()` a GStreamer mapped buffer; the video path stays zero-copy.
- Types shared with the frontend live only in `rkvm-proto`.
- Tests are integration tests in each crate's `tests/`; changing the RPC method set means updating `app/tests/rpc_methods.txt`.
- Dependency pins in the root `Cargo.toml` are deliberate (AGENTS.md Gotcha 11).

## Web UI

[`docs/design-system.md`](docs/design-system.md) is authoritative; every UI change follows it and extends it in the same PR. Raw colors, sizes, radii and durations only in `crates/rkvm-web/style/tokens.css`; shared components in `crates/rkvm-web/src/ui`; every visible string is an `i18n.t("中文", "English")` pair; nothing (no `backdrop-filter`, blur, animation) over the video.

## `cargo deny` / RUSTSEC

When `cargo deny` turns red on `dev` with no code change, read the deny log first: it is usually a new RUSTSEC advisory or a yanked crate.

- Fix with a lockfile-only bump of that crate (`cargo update -p <crate> [--precise <ver>]`), in both `Cargo.lock` and `crates/rkvm-web/Cargo.lock` if both have it. Check the diff touches only that crate; revert unrelated churn.
- Only when no fixed version is reachable, add an `ignore` entry in `deny.toml` with a one-line reason why the device is not affected.

## Repo hygiene

- PRs target `dev` (default branch). Delete the branch after merge.
- Test, soak and benchmark scripts are throwaway: keep them out of the repo. Only fixes for problems a test actually found are committed.
- No secrets in the repo, docs or PRs (keys, tokens, passwords). LAN IPs are fine.
