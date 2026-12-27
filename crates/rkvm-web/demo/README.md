# UI demo: work on the web UI without a board

The real frontend, talking to a simulated device that runs inside the page. No
RK3588 board, no backend and no GStreamer needed.

```bash
rustup target add wasm32-unknown-unknown
cargo install trunk --locked          # once
cd crates/rkvm-web/demo
trunk serve                           # http://localhost:9000, rebuilds on save
```

Move the mouse and type on the video: the simulated computer shows what it
received. Settings, terminal and OCR work too; changes last until reload.

Add these to the URL to see the other screens:

| URL | Shows |
| --- | --- |
| `?setup` | First-run setup wizard |
| `?login` | Sign-in card (the password is `demo`) |
| `?nosignal` | "No picture" card; "Wake computer" brings the picture back |
| `?atx` / `?dc` | Power controls of the ATX / DC extension |

## How it works

[`device.js`](device.js) replaces `fetch` and `WebSocket` for the device's own
URLs and answers the WebRTC offer with a second `RTCPeerConnection` in the same
page. Video is a canvas stream, and the `rpc`, `hidrpc` and `terminal` data
channels are real, so the Rust code under `../src` runs unchanged. The file is
only part of this demo page and never ships on a device.

A method the simulated device does not know returns "Method not found" and logs a
warning in the console. When the UI starts using a new method, add a reply to
`rpc` in `device.js`.

What it cannot show: real video latency, hardware encoding, USB behaviour on a
real computer. Changes to those need a board.
