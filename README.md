<div align="center">

<img src="docs/assets/social-preview.png" alt="RustKVM: open-source KVM-over-IP for RK3588, written in Rust" width="820">

# RustKVM

**Open-source KVM-over-IP for the Rockchip RK3588, written end to end in Rust.**
Control any computer from your browser at BIOS level: hardware-encoded video over WebRTC,
USB keyboard and mouse emulation, virtual media, ATX power control, and a built-in
MCP endpoint so AI agents can operate the machine too.

[![CI](https://github.com/Rust-KVM/rustkvm/actions/workflows/ci.yml/badge.svg?branch=dev)](https://github.com/Rust-KVM/rustkvm/actions/workflows/ci.yml)
[![Web CI](https://github.com/Rust-KVM/rustkvm/actions/workflows/web.yml/badge.svg?branch=dev)](https://github.com/Rust-KVM/rustkvm/actions/workflows/web.yml)
[![License: GPL-2.0-only](https://img.shields.io/badge/license-GPL--2.0--only-blue.svg)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/rust-edition%202024-orange.svg?logo=rust)](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
[![Platform: RK3588](https://img.shields.io/badge/platform-RK3588%20aarch64-8A2BE2.svg)](#hardware)

[Features](#features) · [Interface](#interface-overview) · [Architecture](#architecture) · [Quick start](#quick-start) · [Build](#building-from-source) · [API](#api-overview) · [Contributing](CONTRIBUTING.md) · [中文](README.zh-CN.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/demo/dark-02-remote-desktop.webp">
  <img src="docs/assets/demo/light-02-remote-desktop.webp" alt="RustKVM web UI showing a Windows 11 target at 3840×2160, 60 fps" width="900">
</picture>

<img src="docs/assets/demo/rustkvm-demo.gif" alt="Driving the target from the browser: moving its cursor, scrolling the GitHub page, clicking the search box and typing WebRTC" width="900">

<sub>The target's own cursor and keyboard, driven from the browser over USB HID while its 4K60 screen streams back. More screenshots under <a href="#interface-overview">Interface overview</a>; full-resolution clip: <a href="docs/assets/demo/rustkvm-demo.webm">WebM</a>.</sub>

</div>

---

## What is RustKVM?

RustKVM turns an RK3588 single-board computer into an **IP-KVM**: plug its HDMI input
and USB OTG port into a target machine, and you get that machine's screen, keyboard,
mouse, storage and power button in a web browser, from boot firmware onwards, with no
software installed on the target.

It is a Rust rewrite of the device side of the [JetKVM](https://github.com/jetkvm/kvm)
approach, re-targeted at the RK3588 so the SoC's **Rockchip MPP** hardware encoder does
the video work. The backend and the browser frontend (Leptos compiled to WebAssembly)
are both Rust and share one protocol crate.

**Who it is for**

- **Homelab and server operators** who want BIOS-level remote access without a
  vendor BMC.
- **Hardware and firmware developers** who need to watch boot, flash images, and
  power-cycle boards remotely.
- **Automation and AI-agent builders**: every device action is a JSON-RPC method,
  reachable over WebRTC, plain HTTP, MQTT, or the Model Context Protocol.

> [!NOTE]
> RustKVM is under active development (workspace version `0.1.0`). The
> [v0.1.0 developer preview](https://github.com/Rust-KVM/rustkvm/releases/tag/v0.1.0) has
> ready-made images for the NanoPC-T6; see [Supported boards](#supported-boards) before
> flashing anything else.

## Features

### Remote console
- **Hardware-accelerated video**: H.264 via Rockchip MPP (`mpph264enc`) in a GStreamer
  pipeline, 60 fps by default, VBR / CBR / AVBR rate control. (The H.265 encoder can be
  selected with `--video-encoder h265`, but WebRTC only negotiates H.264 today.)
- **Zero-copy streaming**: encoded frames go from GStreamer into WebRTC RTP as
  `bytes::Bytes` without a per-frame copy.
- **Low-latency WebRTC** with Opus audio, WebSocket trickle-ICE
  signaling, and a self-healing video pipeline that restarts with backoff.
- **Adjustable quality** and a JPEG screenshot endpoint.
- **EDID control** to present a chosen display identity to the target.

### Input and USB
- **USB HID gadget**: keyboard plus absolute and relative mouse, over a compact binary
  HID-RPC protocol on reliable and unreliable WebRTC data channels.
- **Keyboard layouts** (English US/UK, German, French, Spanish, Italian, Japanese),
  lock-key LED feedback, Ctrl+Alt+Del, text typing, and saved **keyboard macros**.
- **Mouse jiggler** to keep the target awake.
- **Virtual media**: mount an ISO or disk image as a USB CD-ROM or disk, from device
  storage, an HTTP URL, a browser upload over WebRTC, or the bundled
  [netboot.xyz](https://netboot.xyz) image.

### Power and peripherals
- **ATX power control** (power / reset buttons, power and HDD LED state) through GPIO.
- **DC power extension** with on / off and restore-on-boot policy.
- **Wake-on-LAN** with a saved device list.
- A **web terminal** on the device.

### Automation and integration
- **JSON-RPC 2.0 API** with 120+ methods, the same set the web UI uses.
- **MCP server** at `POST /mcp`: screenshots, typing, key combos, mouse, power and a
  generic `rpc_call` tool, so Claude and other MCP clients can drive the target machine.
- **API tokens** (`Authorization: Bearer rkvm_…`), stored only as SHA-256 hashes.
- **MQTT with Home Assistant discovery**: ATX buttons, power and HDD LEDs, DC power
  switch and voltage / current / power sensors.
- **Prometheus metrics** at `/metrics` and an aggregated health report at
  `/device/health`.
- **OpenAPI document** at `/api-doc/openapi.json` with a Scalar UI at `/scalar-ui`.

### Network and security
- **HTTPS by default** with a self-signed certificate generated at startup (`rustls` +
  `rcgen`), or a custom certificate.
- **Local auth**: password (bcrypt) or no-password mode, a first-run setup wizard, and
  rate-limited login with exponential backoff.
- **mDNS** (`rustkvm.local`), static IP or DHCP, Tailscale status, and
  optional cloud relay with OIDC.
- **Failsafe mode**, entered after a video-pipeline crash or on demand, so the device
  stays reachable for recovery.

## Interface overview

The web UI is a single-page app served by the device itself.

| Area | What you get |
| --- | --- |
| **Sidebar** | Remote desktop, device terminal (root shell on the KVM device), settings. Pin it open or let it collapse. |
| **Video view** | The live target screen. Click to capture keyboard and mouse; a "no signal" card when the host sends no HDMI. |
| **Toolbar** | Absolute / relative mouse, stream quality, device audio, Ctrl+Alt+Del, OCR copy of on-screen text (on the device NPU, Chinese and English; see docs/vision.md), focus mode, fullscreen, Caps / Num / Scroll Lock LEDs reported by the target. |
| **Settings** | Searchable pages: General (appearance, language), Video (EDID), Keyboard & mouse (layout, USB devices, macros, jiggler), Virtual media, Network (IP, Wake-on-LAN, MQTT, cloud, Tailscale status), Access & security (password, SSH, HTTPS certificate), Hardware (ATX / DC power, extension), System (reboot, firmware update, log level, developer mode, about, factory reset). |

First launch opens a **setup wizard** where you choose password or no-password mode.

| | Light | Dark |
| --- | --- | --- |
| **Remote desktop** | <img src="docs/assets/demo/light-02-remote-desktop.webp" width="400" alt="Remote desktop, light"> | <img src="docs/assets/demo/dark-02-remote-desktop.webp" width="400" alt="Remote desktop, dark"> |
| **Sidebar pinned** | <img src="docs/assets/demo/light-03-sidebar-pinned.webp" width="400" alt="Sidebar pinned, light"> | <img src="docs/assets/demo/dark-03-sidebar-pinned.webp" width="400" alt="Sidebar pinned, dark"> |
| **Settings** | <img src="docs/assets/demo/light-04-settings-general.webp" width="400" alt="Settings, General page, light"> | <img src="docs/assets/demo/dark-04-settings-general.webp" width="400" alt="Settings, General page, dark"> |
| **Focus mode** | <img src="docs/assets/demo/light-09-focus-mode.webp" width="400" alt="Focus mode, light"> | <img src="docs/assets/demo/dark-09-focus-mode.webp" width="400" alt="Focus mode, dark"> |
| **Connect** | <img src="docs/assets/demo/light-01-connect.webp" width="400" alt="Connect card"> | |

<img src="docs/assets/demo/rustkvm-ui-tour.gif" alt="Pinning the sidebar, opening Settings and switching to the dark theme" width="800">

Click any image for full size. How these were captured and their sources: [docs/assets/demo/README.md](docs/assets/demo/README.md).

## Architecture

```mermaid
flowchart LR
    subgraph Target["Target computer"]
        HDMI[HDMI out]
        USB[USB port]
        ATX[ATX header]
    end

    subgraph Device["RK3588 running rustkvm_app"]
        CAP["HDMI-RX capture<br/>/dev/video0"] --> MPP["GStreamer + MPP<br/>H.264 / H.265"]
        MPP --> RTC["WebRTC<br/>video, audio, data channels"]
        RTC --> RPC["JSON-RPC registry<br/>120+ methods"]
        RTC --> HID["HID-RPC"]
        HID --> GADGET["USB gadget<br/>HID + mass storage"]
        RPC --> GPIO["ATX / DC power<br/>GPIO, sysfs"]
        WEB["Salvo HTTPS<br/>REST, WebSocket signaling, /mcp, /metrics"] --> RPC
        MQTT["MQTT + Home Assistant"] --> RPC
    end

    HDMI --> CAP
    GADGET --> USB
    GPIO --> ATX

    Browser["Browser<br/>Leptos / WASM UI"] <--> RTC
    Browser <--> WEB
    Agent["AI agent<br/>MCP client"] --> WEB
```

All transports funnel into one transport-agnostic JSON-RPC registry, so a method added
once is available to the UI, HTTP, MQTT and MCP.

### Repository layout

```text
rustkvm/
├── app/                  # device binary `rustkvm_app` (web server, video, USB, RPC, MCP, MQTT)
├── crates/
│   ├── rkvm-core/        # startup wall-clock sync, shared error types
│   ├── rkvm-net/         # mDNS, Wake-on-LAN, Tailscale CLI, local-IP discovery
│   ├── rkvm-proto/       # protocol types shared with the frontend (HID-RPC, JSON-RPC, keymaps)
│   └── rkvm-web/         # Leptos 0.8 CSR frontend, built with Trunk (not a workspace member)
├── assets/images/        # built-in virtual-media images
├── ci/                   # Docker images: cross toolchain, devkit, firmware builder
├── os/rk3588/            # firmware layer: pinned SDK manifest, patches, rootfs overlay
├── scripts/              # devkit.sh, build-app.sh, build-firmware.sh
├── rust/                 # rust-lang/rust submodule for the self-built stage2 toolchain
└── dev_deploy.sh         # build and deploy to a device over SSH
```

[`AGENTS.md`](AGENTS.md) holds the full module tree, conventions and gotchas.

## Hardware

| Component | Requirement |
| --- | --- |
| SoC | Rockchip **RK3588** (aarch64), with Rockchip MPP and the `gstreamer-rockchip` plugins |
| Video in | HDMI-RX exposed as a V4L2 device (`/dev/video0` by default) |
| USB | OTG / device-mode port for the USB HID and mass-storage gadget |
| Power control | Optional ATX and DC extension boards wired to GPIO |
| OS | Buildroot-based Linux image for RK3588 (see [Building from source](#building-from-source)) |

## Supported boards

| Board | Status |
| --- | --- |
| FriendlyElec **NanoPC-T6** | Verified: the release image is built for it, and it is what we develop and test on |
| Orange Pi 5 Plus | Not working: a user reported that the release image does not boot ([#97](https://github.com/Rust-KVM/rustkvm/issues/97)). It likely needs its own bootloader and device tree |
| Other RK3588 boards with HDMI-IN | Untested, help wanted |

The application itself is not tied to one board. It needs a kernel with the Rockchip
HDMI-RX driver (`/dev/video0`) and `CONFIG_USB_CONFIGFS_F_HID` (`/dev/hidg*`), plus
Rockchip MPP; stock vendor images often lack the first two. Tried another board? Open an
issue with the board name, kernel version and what worked, even if nothing did.

## How it compares

RustKVM sits next to two well-known open-source IP-KVMs and borrows ideas from both.

| | **RustKVM** | [JetKVM](https://github.com/jetkvm/kvm) | [PiKVM](https://github.com/pikvm/pikvm) |
| --- | --- | --- | --- |
| Hardware | RK3588 boards with HDMI-IN ([verified: NanoPC-T6](#supported-boards)) | JetKVM device | Raspberry Pi + capture board |
| Device software | Rust | Go | Python |
| Web UI | Rust / WebAssembly (Leptos) | React | JavaScript |
| License | GPL-2.0-only | GPL-2.0 | GPL-3.0 |

What RustKVM focuses on:

- **RK3588 headroom**: an 8-core SoC with a hardware H.264 / H.265 encoder, so video
  encoding stays off the CPU.
- **One language end to end**: backend, frontend and the shared protocol crate are all
  Rust, and the tree carries no hand-written C (EDID ioctls go through `rustix`).
- **Agent-ready API**: every action is a JSON-RPC method, exposed over HTTP, MQTT and a
  built-in MCP endpoint with API-token auth.

## Quick start

The full walkthrough, including flashing and wiring, is in
[docs/getting-started.md](docs/getting-started.md).

1. **Flash** a firmware image to a microSD card ([docs/quickstart.md](docs/quickstart.md)),
   from a release or built yourself (next section). It already runs RustKVM.
2. **Open** `https://<device_ip>/` (or `https://rustkvm.local/`) and accept the
   self-signed certificate.
3. **Finish the setup wizard**, then click the video view to take control.
4. **Deploy your own build** (optional): enable SSH under Settings → Security → SSH access
   and Settings → System → Developer mode, then

   ```bash
   ./dev_deploy.sh -r <device_ip>   # builds in the devkit unless you have stage2
   ```

Useful runtime flags (all also settable via `RUSTKVM_*` environment variables, see
`rustkvm_app --help`):

```bash
rustkvm_app --video-encoder h265 --video-bitrate 20000000 --video-fps 60 \
            --mdns-hostname rustkvm --log-level info
```

## Building from source

RustKVM has two build products: the **WASM frontend** (any host, stable Rust) and the
**device binary** (cross-compiled for `aarch64-unknown-linux-gnu`). The frontend is
embedded into the binary at compile time, so build it first.

**Quickest path, any Linux host with Docker:**

```bash
scripts/devkit.sh run scripts/build-app.sh   # → out/app/rustkvm_app-aarch64-unknown-linux-gnu
scripts/devkit.sh firmware                   # → out/firmware/ SD and eMMC images
```

Only Docker and git are needed; the images are public and pulled without a login.
Pinned versions, disk space, caches, proxies and the firmware build are covered in
[`docs/building.md`](docs/building.md); renaming and rebranding your build in
[`docs/customizing.md`](docs/customizing.md). The manual setup below is what the
containers automate, and you only need it to work without Docker.

### 1. Frontend (any host)

```bash
rustup target add wasm32-unknown-unknown
cargo install trunk
cd crates/rkvm-web
trunk build --release      # output: crates/rkvm-web/dist/
# trunk serve              # dev server on :9000
```

### 2. Host build (x86_64, for development and tests)

The workspace compiles and tests on an x86_64 Linux host, which is what CI does. It does
not stream video there (no MPP), but it is the fastest loop for backend work.

```bash
sudo apt install libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
mkdir -p crates/rkvm-web/dist && touch crates/rkvm-web/dist/index.html   # or a real Trunk build
cargo +nightly clippy --workspace --release --all-targets -- -D warnings
cargo +nightly test --workspace
```

### 3. Device build (aarch64 / RK3588)

Without Docker, the binary needs the Buildroot RK3588 host toolchain and a nightly Rust
with `rust-src` (`-Z build-std`). The reference workbench uses a self-built `stage2`
toolchain, which `rust-toolchain.toml` names; with the pinned nightly instead, set
`RUSTUP_TOOLCHAIN=nightly-2026-06-14` (this is what the devkit does).

<details>
<summary><b>Step-by-step cross-compilation setup</b></summary>

```mermaid
graph LR
    A[Buildroot SDK] --> B[RK3588 host toolchain<br/>/opt/rk3588-buildkit]
    B --> C[Rust stage2 toolchain<br/>rust/ submodule]
    C --> D[rustkvm_app<br/>aarch64]
```

**Prerequisites** (Ubuntu 24.04, WSL2 works):

```bash
sudo apt update
sudo apt install pkg-config gcc-arm-linux-gnueabihf clang llvm-dev libclang-dev unzip \
  build-essential zstd device-tree-compiler gperf libnl-3-dev libdbus-1-dev \
  libelf-dev libmpc-dev dwarves bc openssl flex bison libssl-dev python3 \
  python-is-python3 texinfo kmod cmake
```

**Buildroot host toolchain.** Build the firmware once (`scripts/build-firmware.sh`, on a
Linux filesystem; a Windows drive breaks the SDK's symlinks) and copy its host dir:

```bash
sudo mkdir -p /opt/rk3588-buildkit
sudo cp -r ~/rustkvm-sdk/rk3588/buildroot/output/rockchip_rk3588/host/* /opt/rk3588-buildkit/
```

Or copy it out of the published image:

```bash
docker create --name bk ghcr.io/rust-kvm/rk3588-buildkit:20250527
sudo docker cp bk:/opt/rk3588-buildkit /opt/ && docker rm bk
```

The [`buildkit`](.github/workflows/buildkit.yml) workflow can also build this toolchain
and publish it as the `ghcr.io/<owner>/rk3588-buildkit` container image.

**Rust stage2 toolchain** (optional; skip it to use the pinned nightly). In the `rust/` submodule, create `bootstrap.toml`:

```toml
[build]
target = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]

[target.aarch64-unknown-linux-gnu]
cc = "/opt/rk3588-buildkit/bin/aarch64-buildroot-linux-gnu-gcc"
```

then build and link it:

```bash
git submodule update --init rust
cd rust
./x build --stage 2
rustup toolchain link stage2 build/x86_64-unknown-linux-gnu/stage2
```

</details>

**Build the binary** (the `panic_abort` std variant is required because the release
profile sets `panic = "abort"`):

```bash
cargo +stage2 build -Z build-std=std,panic_abort \
  --target aarch64-unknown-linux-gnu -p rustkvm --bin rustkvm_app --release
# → target/aarch64-unknown-linux-gnu/release/rustkvm_app
# without stage2: rustup toolchain install nightly-2026-06-14 --component rust-src \
#   --target aarch64-unknown-linux-gnu, then replace +stage2 with +nightly-2026-06-14
```

## API overview

Every endpoint below except the public ones requires a session cookie or an
`Authorization: Bearer <api token>` header. Full details are in
[`docs/api.md`](docs/api.md).

| Interface | Endpoint | Purpose |
| --- | --- | --- |
| Web UI | `GET /` | Single-page app (embedded) |
| JSON-RPC over HTTP | `POST /device/rpc` | Call any of the 120+ RPC methods |
| MCP | `POST /mcp` | Model Context Protocol (Streamable HTTP, JSON responses) |
| WebRTC | `GET /webrtc/signaling/client` (WebSocket), `POST /webrtc/session` | Video, audio, and the `rpc` / `hidrpc` data channels |
| Screenshot | `GET /device/screenshot` | Current screen as JPEG |
| Health | `GET /device/health` | `ok` / `degraded` plus issues |
| Metrics | `GET /metrics` | Prometheus (public) |
| OpenAPI | `GET /api-doc/openapi.json`, `/scalar-ui` | HTTP API schema |

```bash
# Create an API token once (from a logged-in session), then call any method with it.
curl -k https://rustkvm.local/device/rpc \
  -H "Authorization: Bearer $RUSTKVM_TOKEN" \
  -d '{"jsonrpc":"2.0","id":1,"method":"getHealth"}'
```

Connect an MCP client such as Claude Code:

```bash
claude mcp add --transport http rustkvm https://rustkvm.local/mcp \
  --header "Authorization: Bearer $RUSTKVM_TOKEN"
```

## Documentation

- [`docs/quickstart.md`](docs/quickstart.md): flash a release image and log in
- [`docs/getting-started.md`](docs/getting-started.md): flash, deploy, wire up and log in on an RK3588 board
- [`docs/building.md`](docs/building.md): Docker devkit, application and firmware builds
- [`docs/customizing.md`](docs/customizing.md): your own hostname, name, USB IDs and firmware version
- [`docs/api.md`](docs/api.md): HTTP, JSON-RPC, MCP, HID-RPC and metrics reference
- [`AGENTS.md`](AGENTS.md): architecture, module tree, coding conventions and gotchas
- [`CONTRIBUTING.md`](CONTRIBUTING.md): development workflow and quality gates
- [`SECURITY.md`](SECURITY.md): how to report a vulnerability
- [`CHANGELOG.md`](CHANGELOG.md): release history

## Contributing

You do not need a board to help with the web UI: `cd crates/rkvm-web/demo && trunk serve`
runs it against a simulated device in your browser
([how](crates/rkvm-web/demo/README.md)). Reports from other RK3588 boards are just as
useful, see [Supported boards](#supported-boards).

Issues and pull requests are welcome. Read [`CONTRIBUTING.md`](CONTRIBUTING.md) first:
the project enforces `rustfmt`, `clippy -D warnings` with no `#[allow]` suppressions,
`cargo deny`, and integration tests on every PR. Please follow the
[Code of Conduct](CODE_OF_CONDUCT.md).

## Support and sponsorship

If RustKVM is useful to you, consider supporting its development.

BTC: `bc1q3pgq8mc7dm9vvygd7aatq4hnt7j596jcjughm3`

## Citing

If you use RustKVM in research or a publication, GitHub's **Cite this repository**
button (from [`CITATION.cff`](CITATION.cff)) gives a ready-made reference.

## License

RustKVM is licensed under the [GNU General Public License v2.0 only](LICENSE)
(`GPL-2.0-only`).
