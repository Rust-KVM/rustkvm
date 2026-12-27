use rkvm_proto::hidrpc::HID_KEY_BUFFER_SIZE;
use rkvm_proto::keymap::{
    Key, MOD_LEFT_ALT, MOD_LEFT_CTRL, MOD_LEFT_META, MOD_LEFT_SHIFT, MOD_RIGHT_ALT,
    code_to_modifier, code_to_usage, combo_to_macro_steps, parse_combo, resolve_key,
    text_to_macro_steps,
};
use rkvm_proto::layout::KeyboardLayout::{self, De, Es, Fr, It, Jp, Uk, Us};

const NO_KEYS: [u8; HID_KEY_BUFFER_SIZE] = [0; HID_KEY_BUFFER_SIZE];

fn keys(first: &[u8]) -> [u8; HID_KEY_BUFFER_SIZE] {
    let mut out = NO_KEYS;
    out[..first.len()].copy_from_slice(first);
    out
}

#[test]
fn dom_codes_map_to_hid_usages() {
    assert_eq!(code_to_usage("KeyA"), Some(0x04));
    assert_eq!(code_to_usage("KeyZ"), Some(0x1d));
    assert_eq!(code_to_usage("Digit0"), Some(0x27));
    assert_eq!(code_to_usage("Enter"), Some(0x28));
    assert_eq!(code_to_usage("F24"), Some(0x73));
    assert_eq!(code_to_usage("ShiftLeft"), None);
    assert_eq!(code_to_modifier("ShiftLeft"), Some(MOD_LEFT_SHIFT));
    assert_eq!(code_to_modifier("MetaRight"), Some(1 << 7));
}

#[test]
fn every_printable_ascii_character_is_typeable() {
    for layout in KeyboardLayout::ALL {
        for c in (0x20u8..0x7f).map(char::from) {
            // The Italian Windows layout has neither.
            let missing = layout == It && matches!(c, '~' | '`');
            assert_eq!(layout.keystrokes(c).is_none(), missing, "{c:?} on {}", layout.code());
        }
    }
}

#[test]
fn shifted_characters_use_shift_on_the_base_key() {
    assert_eq!(Us.key_for('a'), Some((0, 0x04)));
    assert_eq!(Us.key_for('A'), Some((MOD_LEFT_SHIFT, 0x04)));
    assert_eq!(Us.key_for('1'), Some((0, 0x1e)));
    assert_eq!(Us.key_for('!'), Some((MOD_LEFT_SHIFT, 0x1e)));
    assert_eq!(Us.key_for('?'), Some((MOD_LEFT_SHIFT, 0x38)));
    assert_eq!(Us.key_for('é'), None);
}

#[test]
fn characters_follow_the_layout_of_the_target() {
    let altgr_shift = MOD_RIGHT_ALT | MOD_LEFT_SHIFT;
    for (layout, c, key) in [
        (Uk, '"', (MOD_LEFT_SHIFT, 0x1f)),
        (Uk, '#', (0, 0x31)),
        (Uk, '\\', (0, 0x64)),
        (De, 'z', (0, 0x1c)),
        (De, '@', (MOD_RIGHT_ALT, 0x14)),
        (De, '~', (MOD_RIGHT_ALT, 0x30)),
        (De, '|', (MOD_RIGHT_ALT, 0x64)),
        (De, '\\', (MOD_RIGHT_ALT, 0x2d)),
        (Fr, 'a', (0, 0x14)),
        (Fr, '1', (MOD_LEFT_SHIFT, 0x1e)),
        (Fr, '/', (MOD_LEFT_SHIFT, 0x37)),
        (Fr, '@', (MOD_RIGHT_ALT, 0x27)),
        (Es, 'ñ', (0, 0x33)),
        (Es, '{', (MOD_RIGHT_ALT, 0x34)),
        (It, '@', (MOD_RIGHT_ALT, 0x33)),
        (It, '{', (altgr_shift, 0x2f)),
        (It, '}', (altgr_shift, 0x30)),
        (Jp, '@', (0, 0x2f)),
        (Jp, '_', (MOD_LEFT_SHIFT, 0x87)),
        (Jp, '|', (MOD_LEFT_SHIFT, 0x89)),
    ] {
        assert_eq!(layout.keystrokes(c), Some(vec![key]), "{c:?} on {}", layout.code());
    }
}

#[test]
fn accent_keys_are_followed_by_the_key_they_wait_for() {
    let space = (0, 0x2c);
    assert_eq!(De.keystrokes('^'), Some(vec![(0, 0x35), space]));
    assert_eq!(De.keystrokes('`'), Some(vec![(MOD_LEFT_SHIFT, 0x2e), space]));
    assert_eq!(Fr.keystrokes('ê'), Some(vec![(0, 0x2f), (0, 0x08)]));
    assert_eq!(Es.keystrokes('Ü'), Some(vec![(MOD_LEFT_SHIFT, 0x34), (MOD_LEFT_SHIFT, 0x18)]));
    assert_eq!(Us.keystrokes('ê'), None);
}

#[test]
fn key_names_accept_codes_aliases_and_characters() {
    assert_eq!(resolve_key("ControlLeft", Us), Some(Key::Modifier(MOD_LEFT_CTRL)));
    assert_eq!(resolve_key("CTRL", Us), Some(Key::Modifier(MOD_LEFT_CTRL)));
    assert_eq!(resolve_key("win", Us), Some(Key::Modifier(MOD_LEFT_META)));
    assert_eq!(resolve_key("AltGr", Us), Some(Key::Modifier(MOD_RIGHT_ALT)));
    assert_eq!(resolve_key("Delete", Us), Some(Key::Usage(0x4c)));
    assert_eq!(resolve_key("del", Us), Some(Key::Usage(0x4c)));
    assert_eq!(resolve_key("esc", Us), Some(Key::Usage(0x29)));
    assert_eq!(resolve_key("f5", Us), Some(Key::Usage(0x3e)));
    assert_eq!(resolve_key("F12", Us), Some(Key::Usage(0x45)));
    assert_eq!(resolve_key("c", Us), Some(Key::Usage(0x06)));
    assert_eq!(resolve_key("C", Us), Some(Key::Usage(0x06)));
    assert_eq!(resolve_key("/", Us), Some(Key::Usage(0x38)));
    assert_eq!(resolve_key("f25", Us), None);
    assert_eq!(resolve_key("nope", Us), None);
}

#[test]
fn combo_collects_modifiers_and_keys() {
    assert_eq!(
        parse_combo("Ctrl+Alt+Delete", Us).unwrap(),
        (MOD_LEFT_CTRL | MOD_LEFT_ALT, keys(&[0x4c]))
    );
    assert_eq!(parse_combo(" win + r ", Us).unwrap(), (MOD_LEFT_META, keys(&[0x15])));
    assert_eq!(parse_combo("shift", Us).unwrap(), (MOD_LEFT_SHIFT, NO_KEYS));
    assert_eq!(parse_combo("a+a", Us).unwrap(), (0, keys(&[0x04])));
}

#[test]
fn combo_characters_mean_the_key_that_carries_them() {
    assert_eq!(parse_combo("ctrl+z", De).unwrap(), (MOD_LEFT_CTRL, keys(&[0x1c])));
    assert_eq!(parse_combo("ctrl+KeyZ", De).unwrap(), (MOD_LEFT_CTRL, keys(&[0x1d])));
}

#[test]
fn combo_rejects_bad_input() {
    assert!(parse_combo("", Us).is_err());
    assert!(parse_combo("ctrl++", Us).is_err());
    assert!(parse_combo("ctrl+banana", Us).is_err());
    assert!(parse_combo("a+b+c+d+e+f+g", Us).is_err());
    assert!(parse_combo("a+b+c+d+e+f", Us).is_ok());
}

#[test]
fn combo_steps_press_then_release() {
    let steps = combo_to_macro_steps("ctrl+c", 80, Us).unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(
        (steps[0].modifier, steps[0].keys, steps[0].delay),
        (MOD_LEFT_CTRL, keys(&[0x06]), 80)
    );
    assert_eq!((steps[1].modifier, steps[1].keys), (0, NO_KEYS));
}

#[test]
fn text_steps_release_between_every_character() {
    let steps = text_to_macro_steps("Hi\r\n", 15, Us).unwrap();
    assert_eq!(steps.len(), 6, "\\r is skipped, three characters remain");
    assert_eq!((steps[0].modifier, steps[0].keys), (MOD_LEFT_SHIFT, keys(&[0x0b])));
    assert_eq!((steps[2].modifier, steps[2].keys), (0, keys(&[0x0c])));
    assert_eq!((steps[4].modifier, steps[4].keys), (0, keys(&[0x28])));
    for release in steps.iter().skip(1).step_by(2) {
        assert_eq!((release.modifier, release.keys), (0, NO_KEYS));
    }
    assert!(steps.iter().all(|s| s.delay == 15));
}

#[test]
fn text_steps_name_the_unsupported_character() {
    let err = text_to_macro_steps("ok ✓", 10, Us).unwrap_err().to_string();
    assert!(err.contains('✓') && err.contains("index 3"), "{err}");
    assert!(text_to_macro_steps("", 10, Us).unwrap().is_empty());
}
