mod keymap;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gloo_timers::callback::Timeout;
use js_sys::{ArrayBuffer, Uint8Array};
use rkvm_proto::hidrpc::{
    Message, new_handshake_message, new_keyboard_report_message, new_mouse_report_message,
    new_pointer_report_message,
};
use rkvm_proto::keymap::{MOD_LEFT_META, MOD_LEFT_SHIFT, MOD_RIGHT_META, MOD_RIGHT_SHIFT};
use serde_json::json;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{
    EventTarget, HtmlVideoElement, KeyboardEvent, MessageEvent, MouseEvent, RtcDataChannelType,
    WheelEvent,
};

use crate::net::peer::Peer;
use crate::rpc::RpcClient;

pub type MouseMode = Rc<Cell<bool>>;

/// The live connection the input listeners send to. Listeners are attached to
/// the page once and read this slot on every event, so a reconnect only swaps
/// the slot and a lost connection (slot `None`) silently drops input.
pub type Session = Rc<RefCell<Option<(Rc<Peer>, Rc<RpcClient>)>>>;

/// After a button change the pointer state goes out again at these delays: it
/// travels on the lossy channel, and a lost release would leave the host dragging
/// until the pointer moves.
const BUTTON_REPEAT_MS: [u32; 2] = [30, 120];

#[derive(Default)]
struct KbState {
    modifiers: u8,
    keys: Vec<u8>,
}

impl KbState {
    fn press(&mut self, usage: u8) {
        if !self.keys.contains(&usage) && self.keys.len() < 6 {
            self.keys.push(usage);
        }
    }

    fn release(&mut self, usage: u8) -> bool {
        let held = self.keys.contains(&usage);
        self.keys.retain(|&k| k != usage);
        held
    }
}

/// The pointer as last sent to the host. `buttons` holds only buttons that went
/// down on the video, not ones pressed in the UI and dragged over it.
#[derive(Default, Clone, Copy)]
struct PointerState {
    relative: bool,
    x: i32,
    y: i32,
    buttons: u8,
}

impl PointerState {
    /// Repeats the held state without moving the pointer.
    fn send(self, peer: &Peer) {
        let msg = if self.relative {
            new_mouse_report_message(0, 0, self.buttons)
        } else {
            new_pointer_report_message(self.x, self.y, self.buttons)
        };
        let _ = peer.hidrpc_unreliable_nonordered.send_with_u8_array(&msg.marshal());
    }
}

/// Per-connection setup of the HID channels: binary framing and handshake.
pub fn init_channels(peer: &Peer) {
    peer.hidrpc.set_binary_type(RtcDataChannelType::Arraybuffer);
    let _ = peer.hidrpc.send_with_u8_array(&new_handshake_message().marshal());
    let on_msg = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
        if let Ok(buf) = ev.data().dyn_into::<ArrayBuffer>() {
            let bytes = Uint8Array::new(&buf).to_vec();
            if let Ok(msg) = Message::unmarshal(&bytes) {
                tracing::debug!("hidrpc inbound: {:?}", msg.r#type);
            }
        }
    });
    peer.hidrpc.set_onmessage(Some(on_msg.as_ref().unchecked_ref()));
    on_msg.forget();
}

/// Attaches keyboard and mouse listeners. Call once per page; see [`Session`].
pub fn attach(video: HtmlVideoElement, session: Session, mouse_mode: MouseMode) {
    let kb = Rc::new(RefCell::new(KbState::default()));
    let pointer = Rc::new(Cell::new(PointerState::default()));
    let window: EventTarget = web_sys::window().expect("window").into();
    let mac = on_mac();

    {
        let session = session.clone();
        let kb = kb.clone();
        let cb = Closure::<dyn FnMut(KeyboardEvent)>::new(move |ev: KeyboardEvent| {
            if ui_owns_keyboard() {
                return;
            }
            ev.prevent_default();
            let code = ev.code();
            let mut st = kb.borrow_mut();
            let mut tapped = None;
            if let Some(bit) = keymap::code_to_modifier(&code) {
                st.modifiers |= bit;
            } else if let Some(usage) = keymap::code_to_usage(&code) {
                st.press(usage);
                // macOS reports no key release while Cmd is down, and Caps Lock
                // as one event per toggle: both reach the host as a short tap.
                let cmd_held = st.modifiers & (MOD_LEFT_META | MOD_RIGHT_META) != 0;
                tapped = (mac && (cmd_held || code == "CapsLock")).then_some(usage);
            } else {
                return;
            }
            if let Some((peer, _)) = session.borrow().as_ref() {
                send_keyboard(peer, &st);
                if let Some(usage) = tapped {
                    st.release(usage);
                    send_keyboard(peer, &st);
                }
            } else if let Some(usage) = tapped {
                st.release(usage);
            }
        });
        let _ = window.add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    {
        let session = session.clone();
        let kb = kb.clone();
        let cb = Closure::<dyn FnMut(KeyboardEvent)>::new(move |ev: KeyboardEvent| {
            // A key pressed for the host is always released to it, even if
            // focus moved into the UI while it was held.
            let local = ui_owns_keyboard();
            let code = ev.code();
            let mut st = kb.borrow_mut();
            let held = if let Some(bit) = keymap::code_to_modifier(&code) {
                let held = st.modifiers & bit != 0;
                st.modifiers &= !bit;
                // Windows reports only the last release when both Shift keys
                // were down.
                if bit & (MOD_LEFT_SHIFT | MOD_RIGHT_SHIFT) != 0 && !ev.shift_key() {
                    st.modifiers &= !(MOD_LEFT_SHIFT | MOD_RIGHT_SHIFT);
                }
                // A key held before Cmd went down lost its release as well.
                if mac && bit & (MOD_LEFT_META | MOD_RIGHT_META) != 0 {
                    st.keys.clear();
                }
                held
            } else if let Some(usage) = keymap::code_to_usage(&code) {
                if mac
                    && code == "CapsLock"
                    && !local
                    && let Some((peer, _)) = session.borrow().as_ref()
                {
                    st.press(usage);
                    send_keyboard(peer, &st);
                    st.release(usage)
                } else {
                    st.release(usage)
                }
            } else {
                return;
            };
            if local && !held {
                return;
            }
            if !local {
                ev.prevent_default();
            }
            if let Some((peer, _)) = session.borrow().as_ref() {
                send_keyboard(peer, &st);
            }
        });
        let _ = window.add_event_listener_with_callback("keyup", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    {
        // Without focus the page gets no more key or button releases (Alt+Tab, a
        // system dialog, the lock screen), so everything held is let go here.
        let session = session.clone();
        let pointer = pointer.clone();
        let cb = Closure::<dyn FnMut()>::new(move || {
            let mut st = kb.borrow_mut();
            let keys_held = st.modifiers != 0 || !st.keys.is_empty();
            *st = KbState::default();
            let held = pointer.get();
            pointer.set(PointerState { buttons: 0, ..held });
            let Some((peer, _)) = session.borrow().clone() else { return };
            if keys_held {
                send_keyboard(&peer, &st);
            }
            if held.buttons != 0 {
                pointer.get().send(&peer);
                repeat_pointer_state(&session, &pointer);
            }
        });
        let _ = window.add_event_listener_with_callback("blur", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    {
        let session = session.clone();
        let video_for_handler = video.clone();
        let mode = mouse_mode.clone();
        let cb = Closure::<dyn FnMut(MouseEvent)>::new(move |ev: MouseEvent| {
            let before = pointer.get();
            // A drag that leaves the video still belongs to the host until the
            // button is up.
            let on_video = ev.target().is_some_and(|t| t == *video_for_handler.as_ref());
            if !on_video && before.buttons == 0 {
                return;
            }
            let down = (ev.buttons() & 0x1f) as u8;
            let pressed = ev.type_() == "mousedown";
            let buttons = if pressed { down } else { down & before.buttons };
            let relative = mode.get();
            let position = if relative {
                Some((before.x, before.y))
            } else {
                abs_position(&video_for_handler, &ev)
            };
            let Some((x, y)) = position else { return };
            let state = PointerState { relative, x, y, buttons };
            pointer.set(state);

            let Some((peer, _)) = session.borrow().clone() else { return };
            if relative {
                if pressed && !pointer_locked(&video_for_handler) {
                    video_for_handler.request_pointer_lock();
                }
                let dx = ev.movement_x().clamp(-127, 127) as i8;
                let dy = ev.movement_y().clamp(-127, 127) as i8;
                if dx == 0 && dy == 0 && ev.type_() == "mousemove" {
                    return;
                }
                let bytes = new_mouse_report_message(dx, dy, buttons).marshal();
                let _ = peer.hidrpc_unreliable_nonordered.send_with_u8_array(&bytes);
            } else {
                state.send(&peer);
            }
            if buttons != before.buttons {
                repeat_pointer_state(&session, &pointer);
            }
        });
        let target: &EventTarget = video.as_ref();
        let _ = target.add_event_listener_with_callback("mousedown", cb.as_ref().unchecked_ref());
        for name in ["mousemove", "mouseup"] {
            let _ = window.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
        }
        cb.forget();
    }

    {
        let cb = Closure::<dyn FnMut(MouseEvent)>::new(move |ev: MouseEvent| ev.prevent_default());
        let target: &EventTarget = video.as_ref();
        let _ = target.add_event_listener_with_callback("contextmenu", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    {
        let cb = Closure::<dyn FnMut(WheelEvent)>::new(move |ev: WheelEvent| {
            ev.prevent_default();
            let wheel_y = clamp_wheel(ev.delta_y());
            if wheel_y == 0 {
                return;
            }
            if let Some((_, rpc)) = session.borrow().as_ref() {
                rpc.notify("wheelReport", json!({ "wheelY": wheel_y, "wheelX": 0 }));
            }
        });
        let target: &EventTarget = video.as_ref();
        let _ = target.add_event_listener_with_callback("wheel", cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

fn repeat_pointer_state(session: &Session, pointer: &Rc<Cell<PointerState>>) {
    for delay in BUTTON_REPEAT_MS {
        let session = session.clone();
        let pointer = pointer.clone();
        Timeout::new(delay, move || {
            if let Some((peer, _)) = session.borrow().as_ref() {
                pointer.get().send(peer);
            }
        })
        .forget();
    }
}

fn on_mac() -> bool {
    web_sys::window()
        .and_then(|w| w.navigator().platform().ok())
        .is_some_and(|p| p.starts_with("Mac"))
}

fn pointer_locked(_video: &HtmlVideoElement) -> bool {
    web_sys::window().and_then(|w| w.document()).and_then(|d| d.pointer_lock_element()).is_some()
}

/// Whether keys belong to the page instead of the host: a text field, the
/// terminal, an open sheet or dialog (`data-modal`), or chrome
/// (`data-chrome`) reached with the keyboard. A button that was only clicked
/// does not match `:focus-visible`, so typing after a click still goes to the
/// host.
fn ui_owns_keyboard() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .map(|el| {
            matches!(el.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT")
                || el.has_attribute("contenteditable")
                || el.has_attribute("data-term")
                || el.closest("[data-modal]").ok().flatten().is_some()
                || (el.closest("[data-chrome]").ok().flatten().is_some()
                    && el.matches(":focus-visible").unwrap_or(false))
        })
        .unwrap_or(false)
}

fn send_keyboard(peer: &Peer, st: &KbState) {
    let mut keys = [0u8; 6];
    for (slot, &usage) in keys.iter_mut().zip(st.keys.iter()) {
        *slot = usage;
    }
    let bytes = new_keyboard_report_message(st.modifiers, &keys).marshal();
    let _ = peer.hidrpc.send_with_u8_array(&bytes);
}

/// Maps a pointer position on the `<video>` element to the 0..=32767 absolute
/// range. The element uses `object-fit: contain`, so the picture is centered
/// and may have bars on two sides; positions are taken relative to the
/// picture itself and clamped onto its edges when the pointer is on a bar or a
/// drag has left the element.
fn abs_position(video: &HtmlVideoElement, ev: &MouseEvent) -> Option<(i32, i32)> {
    let (cw, ch) = (video.client_width() as f64, video.client_height() as f64);
    if cw <= 0.0 || ch <= 0.0 {
        return None;
    }
    let (left, top, w, h) =
        content_rect(cw, ch, video.video_width() as f64, video.video_height() as f64);
    let rect = video.get_bounding_client_rect();
    let rel_x = ((ev.client_x() as f64 - rect.left() - left) / w).clamp(0.0, 1.0);
    let rel_y = ((ev.client_y() as f64 - rect.top() - top) / h).clamp(0.0, 1.0);
    Some(((rel_x * 32767.0).round() as i32, (rel_y * 32767.0).round() as i32))
}

/// The box the picture occupies inside a `cw` x `ch` element under
/// `object-fit: contain`, as (left, top, width, height). Before the first
/// frame the intrinsic size is 0 and the whole element is used.
fn content_rect(cw: f64, ch: f64, vw: f64, vh: f64) -> (f64, f64, f64, f64) {
    if vw <= 0.0 || vh <= 0.0 {
        return (0.0, 0.0, cw, ch);
    }
    let scale = (cw / vw).min(ch / vh);
    let (w, h) = (vw * scale, vh * scale);
    ((cw - w) / 2.0, (ch - h) / 2.0, w, h)
}

/// Sends a press and a release report. Keyboard reports go over the reliable,
/// ordered `hidrpc` channel: a lost or reordered release would leave keys or
/// modifiers stuck on the host. Only pointer motion uses the unreliable one.
pub fn send_key_combo(peer: &Peer, modifiers: u8, keys: &[u8]) {
    let press = new_keyboard_report_message(modifiers, keys).marshal();
    let _ = peer.hidrpc.send_with_u8_array(&press);
    let release = new_keyboard_report_message(0, &[]).marshal();
    let _ = peer.hidrpc.send_with_u8_array(&release);
}

fn clamp_wheel(delta_y: f64) -> i32 {
    let stepped = if delta_y.abs() >= 100.0 { delta_y / 100.0 } else { delta_y.signum() };
    (-stepped).clamp(-127.0, 127.0) as i32
}
