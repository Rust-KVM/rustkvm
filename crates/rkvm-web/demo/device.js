// A simulated RustKVM device for UI work without a board. See README.md.
// It replaces fetch and WebSocket for the device's URLs and answers the page's
// WebRTC offer from inside the page; the frontend itself runs unmodified.
(() => {
  "use strict";

  const query = new URLSearchParams(location.search);
  const extension = query.has("atx") ? "atx-power" : query.has("dc") ? "dc-power" : "";

  const device = {
    setup: !query.has("setup"),
    password: query.has("login") ? "demo" : null,
    signedIn: !query.has("login"),
    signal: !query.has("nosignal"),
    caps: false,
    layout: "us",
    quality: 1,
    audio: false,
    jiggler: false,
    logLevel: "INFO",
    edid: "",
    sshKey: "",
    devMode: false,
    usbAttached: true,
    usb: { keyboard: true, absolute_mouse: true, relative_mouse: true, mass_storage: true },
    media: null,
    network: { dhcp_enabled: true, static_ip: "", gateway: "192.0.2.1", dns: ["192.0.2.1"] },
    mqtt: { enabled: false, broker: "", port: 1883, username: "", password: "", base_topic: "rustkvm" },
    cloud: { connected: false, url: "", appUrl: "" },
    tls: { mode: "self-signed" },
    extension,
    dc: { isOn: true, restoreState: 1, voltage: 12.1, current: 1.5, power: 18.15 },
    atx: { power: true, hdd: false },
    macros: [
      { id: "demo", name: "Hello", steps: [{ modifiers: ["ShiftLeft"], keys: ["KeyH"], delay: 50 }, { modifiers: [], keys: ["KeyI"], delay: 50 }] },
    ],
  };

  // ---- The simulated computer: a canvas that shows the input it receives ----

  const WIDTH = 1920;
  const HEIGHT = 1080;
  const FPS = 30;
  const canvas = document.createElement("canvas");
  canvas.width = WIDTH;
  canvas.height = HEIGHT;
  const ctx = canvas.getContext("2d");
  const INTRO = ["This is a simulated computer.", "Click here, then type or move the mouse.", ""];
  const host = { x: WIDTH / 2, y: HEIGHT / 2, buttons: 0, lines: [...INTRO], held: [], last: "none yet" };

  function draw() {
    ctx.fillStyle = device.signal ? "#1f2a37" : "#000000";
    ctx.fillRect(0, 0, WIDTH, HEIGHT);
    if (!device.signal) return;
    ctx.fillStyle = "#f5f4ed";
    ctx.fillRect(260, 140, 1400, 760);
    ctx.fillStyle = "#d9d7ca";
    ctx.fillRect(260, 140, 1400, 56);
    ctx.fillStyle = "#30302e";
    ctx.font = "28px ui-sans-serif, system-ui, sans-serif";
    ctx.fillText("Notes", 288, 178);
    ctx.font = "34px ui-monospace, monospace";
    const caret = Date.now() % 1000 < 500 ? "|" : "";
    host.lines.forEach((line, n) => {
      ctx.fillText(line + (n === host.lines.length - 1 ? caret : ""), 300, 260 + n * 48);
    });
    ctx.fillStyle = "#c9d1d9";
    ctx.font = "26px ui-monospace, monospace";
    ctx.fillText(`last input: ${host.last}`, 260, 970);
    ctx.fillText(new Date().toLocaleTimeString(), 1500, 970);
    ctx.fillStyle = host.buttons ? "#c6613f" : "#ffffff";
    ctx.strokeStyle = "#141413";
    ctx.lineWidth = 2;
    ctx.beginPath();
    [[0, 0], [0, 34], [9, 26], [15, 40], [21, 37], [15, 24], [26, 24]].forEach(([dx, dy]) => ctx.lineTo(host.x + dx, host.y + dy));
    ctx.closePath();
    ctx.fill();
    ctx.stroke();
  }

  const clamp = (v, max) => Math.min(Math.max(v, 0), max);

  function movePointer(x, y, buttons) {
    host.x = clamp(x, WIDTH);
    host.y = clamp(y, HEIGHT);
    host.buttons = buttons;
    host.last = `pointer ${Math.round(host.x)}, ${Math.round(host.y)}${buttons ? ` buttons ${buttons}` : ""}`;
  }

  // USB HID usages 0x1e..0x27 and 0x2c..0x38 on a US layout.
  const DIGITS = ["1!", "2@", "3#", "4$", "5%", "6^", "7&", "8*", "9(", "0)"];
  const SYMBOLS = { 0x2c: "  ", 0x2d: "-_", 0x2e: "=+", 0x2f: "[{", 0x30: "]}", 0x31: "\\|", 0x33: ";:", 0x34: "'\"", 0x35: "`~", 0x36: ",<", 0x37: ".>", 0x38: "/?" };

  function typed(usage, shift) {
    if (usage >= 0x04 && usage <= 0x1d) {
      const letter = String.fromCharCode(97 + usage - 0x04);
      return shift !== device.caps ? letter.toUpperCase() : letter;
    }
    const pair = usage >= 0x1e && usage <= 0x27 ? DIGITS[usage - 0x1e] : SYMBOLS[usage];
    return pair ? pair[shift ? 1 : 0] : "";
  }

  function pressKey(usage, modifiers) {
    const row = host.lines.length - 1;
    if (usage === 0x28) {
      host.lines.push("");
      if (host.lines.length > 13) host.lines.shift();
    } else if (usage === 0x2a) {
      if (host.lines[row]) host.lines[row] = host.lines[row].slice(0, -1);
      else if (row > 0) host.lines.pop();
    } else if (usage === 0x39) {
      device.caps = !device.caps;
      emit("keyboardLedState", leds());
    } else if (!(modifiers & ~0x22)) {
      host.lines[row] = (host.lines[row] + typed(usage, (modifiers & 0x22) !== 0)).slice(0, 64);
    }
  }

  function keyboard(modifiers, keys) {
    const down = keys.filter((k) => k !== 0);
    down.filter((k) => !host.held.includes(k)).forEach((k) => pressKey(k, modifiers));
    host.held = down;
    const hex = (n) => `0x${n.toString(16).padStart(2, "0")}`;
    if (modifiers || down.length) host.last = `keys ${down.map(hex).join(" ") || "none"}, modifiers ${hex(modifiers)}`;
  }

  // Binary HID-RPC; the layout is defined in crates/rkvm-proto/src/hidrpc.rs.
  function hidMessage(data) {
    const view = new DataView(data);
    switch (view.getUint8(0)) {
      case 0x02:
        keyboard(view.getUint8(1), Array.from(new Uint8Array(data, 2)));
        break;
      case 0x03:
        movePointer((view.getInt32(1) / 32767) * WIDTH, (view.getInt32(5) / 32767) * HEIGHT, view.getUint8(9));
        break;
      case 0x06:
        movePointer(host.x + view.getInt8(1), host.y + view.getInt8(2), view.getUint8(3));
        break;
    }
  }

  // ---- JSON-RPC ----

  let rpcChannel = null;

  const reply = (id, body) => {
    if (rpcChannel?.readyState === "open") rpcChannel.send(JSON.stringify({ jsonrpc: "2.0", id, ...body }));
  };
  const emit = (method, params) => {
    if (rpcChannel?.readyState === "open") rpcChannel.send(JSON.stringify({ jsonrpc: "2.0", method, params }));
  };
  const leds = () => ({ num_lock: true, caps_lock: device.caps, scroll_lock: false });
  const videoState = () =>
    device.signal
      ? { ready: true, width: WIDTH, height: HEIGHT, fps: FPS }
      : { ready: false, error: "no signal", width: 0, height: 0, fps: 0 };

  function readScreen() {
    const lines = host.lines
      .map((text, n) => ({ text, score: 0.99, rect: { x: 300, y: 230 + n * 48, width: text.length * 20, height: 40 } }))
      .filter((line) => line.text.trim());
    return { width: WIDTH, height: HEIGHT, lines, timings: { prepareMs: 5, detectMs: 40, recognizeMs: 60, totalMs: 105 }, detail: "fast", cached: false };
  }

  const USB_FIELDS = { keyboard: "keyboard", absoluteMouse: "absolute_mouse", relativeMouse: "relative_mouse", massStorage: "mass_storage" };

  // One entry per method the UI calls. The return value is the RPC result.
  const rpc = {
    getVideoState: videoState,
    getKeyboardLedState: leds,
    wheelReport: (p) => { host.last = `wheel ${p.wheelY}`; },
    wakeHost: () => { device.signal = true; emit("videoInputState", videoState()); },
    getAudioConfig: () => ({ enabled: device.audio }),
    setAudioConfig: (p) => ({ enabled: (device.audio = p.params.enabled) }),
    getStreamQualityFactor: () => device.quality,
    setStreamQualityFactor: (p) => { device.quality = p.factor; },
    readScreenText: readScreen,

    getDeviceID: () => "demo-0000",
    getLocalVersion: () => ({ app_version: "demo", system_version: null }),
    getKeyboardLayout: () => device.layout,
    setKeyboardLayout: (p) => { device.layout = p.layout; },
    getKeyboardMacros: () => device.macros,
    setKeyboardMacros: (p) => { device.macros = p.macros; },
    executeKeyboardMacro: () => { host.last = "keyboard macro"; },
    getJigglerState: () => device.jiggler,
    setJigglerState: (p) => { device.jiggler = p.enabled; },
    getUsbDevices: () => device.usb,
    setUsbDeviceState: (p) => { device.usb[USB_FIELDS[p.device]] = p.enabled; },
    getUsbEmulationState: () => device.usbAttached,
    setUsbEmulationState: (p) => { device.usbAttached = p.enabled; },
    getEDID: () => device.edid,
    setEDID: (p) => { device.edid = p.edid; },

    getVirtualMediaState: () => device.media,
    mountWithHTTP: (p) => { device.media = { url: p.url, mode: p.mode }; },
    mountWithStorage: (p) => { device.media = { filename: p.filename, mode: p.mode }; },
    startStorageFileUpload: () => ({ dataChannel: `upload_${Date.now()}` }),
    unmountImage: () => { device.media = null; },

    getNetworkState: () => ({ ip: "192.0.2.10", online: true, gateway: device.network.gateway, dns: device.network.dns }),
    getNetworkSettings: () => device.network,
    setNetworkSettings: (p) => { device.network = p.settings; },
    renewDHCPLease: () => null,
    sendWOLMagicPacket: () => null,
    getMqttSettings: () => device.mqtt,
    setMqttSettings: (p) => { device.mqtt = p.settings; },
    getCloudState: () => device.cloud,
    setCloudUrl: (p) => { Object.assign(device.cloud, { url: p.apiUrl, appUrl: p.appUrl }); },
    deregisterDevice: () => { device.cloud = { connected: false, url: "", appUrl: "" }; },
    getTailscaleStatus: () => ({ online: false, hostname: "", ip_addresses: [] }),

    getSSHKeyState: () => device.sshKey,
    setSSHKeyState: (p) => { device.sshKey = p.sshKey; },
    getDevModeState: () => ({ enabled: device.devMode }),
    setDevModeState: (p) => { device.devMode = p.enabled; },
    getTLSState: () => device.tls,
    setTLSState: (p) => { device.tls = p.state; },

    getActiveExtension: () => device.extension,
    setActiveExtension: (p) => { device.extension = p.extensionId; },
    getATXState: () => device.atx,
    setATXPowerAction: (p) => { if (p.action !== "reset") device.atx.power = !device.atx.power; },
    getDCPowerState: () => device.dc,
    setDCPowerState: (p) => { device.dc.isOn = p.enabled; },
    setDCRestoreState: (p) => { device.dc.restoreState = p.state; },

    getDefaultLogLevel: () => device.logLevel,
    setDefaultLogLevel: (p) => { device.logLevel = p.level; },
    reboot: () => { setTimeout(() => location.reload(), 500); },
    resetConfig: () => null,
    factoryReset: () => null,
  };

  function rpcMessage(text) {
    const { id, method, params } = JSON.parse(text);
    const handler = Object.hasOwn(rpc, method) ? rpc[method] : null;
    if (!handler) {
      console.warn(`demo device: no reply for "${method}", add it to demo/device.js`);
      reply(id, { error: { code: -32601, message: "Method not found" } });
      return;
    }
    try {
      reply(id, { result: handler(params ?? {}) ?? null });
    } catch (e) {
      reply(id, { error: { code: -32603, message: String(e) } });
    }
  }

  // ---- Terminal: enough of a shell to exercise the view ----

  const COMMANDS = {
    help: () => `commands: ${Object.keys(COMMANDS).join(", ")}`,
    uname: () => "Linux rustkvm-demo aarch64 (simulated)",
    date: () => new Date().toString(),
    colors: () => [31, 32, 33, 34, 35, 36].map((c) => `\x1b[${c}mcolor ${c}\x1b[0m`).join(" "),
    seq: () => Array.from({ length: 100 }, (_, n) => n + 1).join("\r\n"),
    clear: () => "\x1b[2J\x1b[H",
  };

  function attachTerminal(channel) {
    let line = "";
    const run = () => {
      const name = line.trim();
      line = "";
      const out = !name ? "" : Object.hasOwn(COMMANDS, name) ? COMMANDS[name]() : `${name}: not found, try help`;
      const newline = name && name !== "clear" ? "\r\n" : "";
      channel.send(`\r\n${out}${newline}# `);
    };
    channel.onmessage = ({ data }) => {
      if (typeof data === "string") return; // window size
      for (const c of new TextDecoder().decode(data)) {
        if (c === "\r") run();
        else if (c === "\x7f") {
          if (line) channel.send("\b \b");
          line = line.slice(0, -1);
        } else if (c >= " ") {
          line += c;
          channel.send(c);
        }
      }
    };
  }

  // ---- WebRTC: the device's end of the connection ----

  const encode = (value) => btoa(JSON.stringify(value));
  const decode = (text) => JSON.parse(atob(text));

  function startDevice(send) {
    const pc = new RTCPeerConnection();
    const stream = canvas.captureStream(FPS);
    stream.getVideoTracks().forEach((track) => {
      track.contentHint = "detail"; // keep text sharp instead of scaling down
      pc.addTrack(track, stream);
    });
    pc.onicecandidate = ({ candidate }) => {
      if (candidate) send({ type: "new-ice-candidate", data: candidate.toJSON() });
    };
    pc.ondatachannel = ({ channel }) => {
      channel.binaryType = "arraybuffer";
      if (channel.label === "rpc") {
        rpcChannel = channel;
        channel.onmessage = ({ data }) => rpcMessage(data);
      } else if (channel.label.startsWith("hidrpc")) {
        channel.onmessage = ({ data }) => hidMessage(data);
      } else if (channel.label === "terminal") {
        attachTerminal(channel);
      }
    };
    return {
      async receive(message) {
        if (message.type === "offer") {
          await pc.setRemoteDescription(decode(message.data.sd));
          await pc.setLocalDescription(await pc.createAnswer());
          send({ type: "answer", data: encode(pc.localDescription) });
        } else if (message.type === "new-ice-candidate") {
          await pc.addIceCandidate(message.data);
        }
      },
      close: () => pc.close(),
    };
  }

  const RealWebSocket = window.WebSocket;

  class SignalingSocket extends EventTarget {
    constructor(url) {
      super();
      this.url = url;
      this.binaryType = "blob";
      this.readyState = RealWebSocket.CONNECTING;
      this.device = startDevice((message) => this.deliver(JSON.stringify(message)));
      // Messages are handled in order: a candidate must wait for the offer.
      this.queue = Promise.resolve();
      setTimeout(() => {
        this.readyState = RealWebSocket.OPEN;
        this.dispatchEvent(new Event("open"));
      });
    }
    deliver(data) {
      if (this.readyState === RealWebSocket.OPEN) this.dispatchEvent(new MessageEvent("message", { data }));
    }
    send(text) {
      if (text === "ping") {
        this.deliver("pong");
        return;
      }
      this.queue = this.queue
        .then(() => this.device.receive(JSON.parse(text)))
        .catch((e) => console.error("demo device: signaling failed", e));
    }
    close() {
      if (this.readyState === RealWebSocket.CLOSED) return;
      this.readyState = RealWebSocket.CLOSED;
      this.device.close();
      this.dispatchEvent(new CloseEvent("close", { wasClean: true, code: 1000 }));
    }
  }

  // Everything else, such as Trunk's live reload, keeps the real WebSocket.
  window.WebSocket = new Proxy(RealWebSocket, {
    construct: (target, args) =>
      new URL(args[0], location.href).pathname === "/webrtc/signaling/client"
        ? new SignalingSocket(args[0])
        : Reflect.construct(target, args),
  });

  // ---- HTTP ----

  const json = (body, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

  const http = {
    "GET /device/status": () => json({ isSetup: device.setup }),
    "GET /device": () => (device.signedIn ? json({ authMode: device.password ? "password" : "noPassword" }) : json({}, 401)),
    "POST /device/setup": (body) => {
      device.setup = true;
      device.password = body.localAuthMode === "password" ? body.password : null;
      return json({});
    },
    "POST /auth/login-local": (body) => {
      device.signedIn = body.password === device.password;
      return json({}, device.signedIn ? 200 : 401);
    },
    "POST /auth/password-local": (body) => {
      device.password = body.password;
      return json({});
    },
    "PUT /auth/password-local": (body) => {
      if (body.oldPassword !== device.password) return json({}, 401);
      device.password = body.newPassword;
      return json({});
    },
  };

  const realFetch = window.fetch.bind(window);
  window.fetch = async (input, init) => {
    const request = new Request(input, init);
    const handler = http[`${request.method} ${new URL(request.url).pathname}`];
    if (!handler) return realFetch(input, init);
    return handler(request.method === "GET" ? {} : await request.json());
  };

  setInterval(draw, 1000 / FPS);
  draw();
})();
