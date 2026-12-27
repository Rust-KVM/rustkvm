use crate::keymap::{MOD_LEFT_SHIFT, MOD_RIGHT_ALT};

/// Usages of the character keys, row by row, in the order the level strings of a
/// [`Table`] list them. The last two exist only on Japanese keyboards.
const KEYS: [u8; 50] = [
    0x35, 0x1e, 0x1f, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2d, 0x2e, //
    0x14, 0x1a, 0x08, 0x15, 0x17, 0x1c, 0x18, 0x0c, 0x12, 0x13, 0x2f, 0x30, //
    0x04, 0x16, 0x07, 0x09, 0x0a, 0x0b, 0x0d, 0x0e, 0x0f, 0x33, 0x34, 0x31, //
    0x64, 0x1d, 0x1b, 0x06, 0x19, 0x05, 0x11, 0x10, 0x36, 0x37, 0x38, //
    0x89, 0x87,
];

const KEY_SPACE: u8 = 0x2c;

const LEVEL_MODIFIERS: [u8; 4] = [0, MOD_LEFT_SHIFT, MOD_RIGHT_ALT, MOD_RIGHT_ALT | MOD_LEFT_SHIFT];

/// Letters an accent key types together with the letter pressed after it.
const ACCENTED: [(char, &str, &str); 5] = [
    ('^', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
    ('¨', "aeiouAEIOU", "äëïöüÄËÏÖÜ"),
    ('`', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
    ('´', "aeiouAEIOU", "áéíóúÁÉÍÓÚ"),
    ('~', "anoANO", "ãñõÃÑÕ"),
];

/// What each key of [`KEYS`] types on the plain, Shift, AltGr and AltGr+Shift
/// levels; a space marks a key without a character. Follows the Windows layouts.
struct Table {
    levels: [&'static str; 4],
    /// Accent keys that wait for the next key; followed by space they type the
    /// accent itself.
    dead: &'static str,
}

const US: Table = Table {
    levels: [
        concat!("`1234567890-=", "qwertyuiop[]", "asdfghjkl;'\\", " zxcvbnm,./"),
        concat!("~!@#$%^&*()_+", "QWERTYUIOP{}", "ASDFGHJKL:\"|", " ZXCVBNM<>?"),
        "",
        "",
    ],
    dead: "",
};

const UK: Table = Table {
    levels: [
        concat!("`1234567890-=", "qwertyuiop[]", "asdfghjkl;'#", "\\zxcvbnm,./"),
        concat!("¬!\"£$%^&*()_+", "QWERTYUIOP{}", "ASDFGHJKL:@~", "|ZXCVBNM<>?"),
        "    €",
        "",
    ],
    dead: "",
};

const DE: Table = Table {
    levels: [
        concat!("^1234567890ß´", "qwertzuiopü+", "asdfghjklöä#", "<yxcvbnm,.-"),
        concat!("°!\"§$%&/()=?`", "QWERTZUIOPÜ*", "ASDFGHJKLÖÄ'", ">YXCVBNM;:_"),
        concat!("  ²³   {[]}\\ ", "@ €        ~", "            ", "|      µ"),
        "",
    ],
    dead: "^´`",
};

const FR: Table = Table {
    levels: [
        concat!("²&é\"'(-è_çà)=", "azertyuiop^$", "qsdfghjklmù*", "<wxcvbn,;:!"),
        concat!(" 1234567890°+", "AZERTYUIOP¨£", "QSDFGHJKLM%µ", ">WXCVBN?./§"),
        concat!("  ~#{[|`\\^@]}", "  €        ¤"),
        "",
    ],
    dead: "^¨~`",
};

const ES: Table = Table {
    levels: [
        concat!("º1234567890'¡", "qwertyuiop`+", "asdfghjklñ´ç", "<zxcvbnm,.-"),
        concat!("ª!\"·$%&/()=?¿", "QWERTYUIOP^*", "ASDFGHJKLÑ¨Ç", ">ZXCVBNM;:_"),
        concat!("\\|@#~ ¬      ", "  €       []", "          {}"),
        "",
    ],
    dead: "`^´¨~",
};

const IT: Table = Table {
    levels: [
        concat!("\\1234567890'ì", "qwertyuiopè+", "asdfghjklòàù", "<zxcvbnm,.-"),
        concat!("|!\"£$%&/()=?^", "QWERTYUIOPé*", "ASDFGHJKLç°§", ">ZXCVBNM;:_"),
        concat!("             ", "  €       []", "         @#"),
        concat!("             ", "          {}"),
    ],
    dead: "",
};

const JP: Table = Table {
    levels: [
        concat!(" 1234567890-^", "qwertyuiop@[", "asdfghjkl;:]", " zxcvbnm,./", "\\"),
        concat!(" !\"#$%&'() =~", "QWERTYUIOP`{", "ASDFGHJKL+*}", " ZXCVBNM<>?", "|_"),
        "",
        "",
    ],
    dead: "",
};

/// Keyboard layout set in the target's operating system. The USB keyboard only
/// sends key positions, so typing a character needs to know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyboardLayout {
    #[default]
    Us,
    Uk,
    De,
    Fr,
    Es,
    It,
    Jp,
    Kr,
}

impl KeyboardLayout {
    pub const ALL: [Self; 8] =
        [Self::Us, Self::Uk, Self::De, Self::Fr, Self::Es, Self::It, Self::Jp, Self::Kr];

    pub fn code(self) -> &'static str {
        match self {
            Self::Us => "us",
            Self::Uk => "uk",
            Self::De => "de",
            Self::Fr => "fr",
            Self::Es => "es",
            Self::It => "it",
            Self::Jp => "jp",
            Self::Kr => "kr",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.code() == code)
    }

    fn table(self) -> &'static Table {
        match self {
            // The Korean layout types ASCII exactly like the US one.
            Self::Us | Self::Kr => &US,
            Self::Uk => &UK,
            Self::De => &DE,
            Self::Fr => &FR,
            Self::Es => &ES,
            Self::It => &IT,
            Self::Jp => &JP,
        }
    }

    /// The (modifier, usage) pair of the key that carries `c`.
    pub fn key_for(self, c: char) -> Option<(u8, u8)> {
        if c == ' ' {
            return Some((0, KEY_SPACE));
        }
        let levels = LEVEL_MODIFIERS.into_iter().zip(self.table().levels);
        levels.into_iter().find_map(|(modifier, level)| {
            let index = level.chars().position(|l| l == c)?;
            Some((modifier, *KEYS.get(index)?))
        })
    }

    /// The key presses that type `c`: one, or two when it needs an accent key.
    pub fn keystrokes(self, c: char) -> Option<Vec<(u8, u8)>> {
        let dead = self.table().dead;
        if let Some(key) = self.key_for(c) {
            return Some(if dead.contains(c) { vec![key, (0, KEY_SPACE)] } else { vec![key] });
        }
        ACCENTED.into_iter().filter(|(accent, ..)| dead.contains(*accent)).find_map(
            |(accent, letters, accented)| {
                let index = accented.chars().position(|a| a == c)?;
                Some(vec![self.key_for(accent)?, self.key_for(letters.chars().nth(index)?)?])
            },
        )
    }
}
