//! Finding text in OCR results and where to click it.

use serde::Serialize;

use crate::types::{Rect, TextLine};

/// Text to look for. Case, whitespace and the width of punctuation are
/// ignored: the recognizer often drops word spaces and writes a full-width
/// `：` or `（` where the screen shows the ASCII one, and the other way round.
pub struct Needle(Vec<char>);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TextMatch {
    /// The whole line the text was found in, as are `score` and `rect`.
    pub text: String,
    pub score: f32,
    /// Where to click: the centre of the matched part of the line.
    pub x: u32,
    pub y: u32,
    pub rect: Rect,
}

impl Needle {
    /// `None` when `text` has nothing but whitespace.
    pub fn new(text: &str) -> Option<Self> {
        let chars: Vec<char> = text.chars().flat_map(fold).collect();
        (!chars.is_empty()).then_some(Self(chars))
    }

    /// Every place the text occurs, in the order of `lines`.
    pub fn find_in(&self, lines: &[TextLine]) -> Vec<TextMatch> {
        lines.iter().flat_map(|line| self.find_in_line(line)).collect()
    }

    fn find_in_line(&self, line: &TextLine) -> Vec<TextMatch> {
        let (center_x, y) = line.rect.center();
        let hay: Vec<(char, u32)> = line
            .text
            .chars()
            .enumerate()
            .flat_map(|(i, c)| {
                let x = line.char_x.get(i).copied().unwrap_or(center_x);
                fold(c).map(move |c| (c, x))
            })
            .collect();
        let mut found = Vec::new();
        let mut start = 0;
        while let Some(part) = hay.get(start..start + self.0.len()) {
            if !part.iter().map(|(c, _)| c).eq(&self.0) {
                start += 1;
                continue;
            }
            if let (Some((_, first)), Some((_, last))) = (part.first(), part.last()) {
                found.push(TextMatch {
                    text: line.text.clone(),
                    score: line.score,
                    x: first.midpoint(*last),
                    y,
                    rect: line.rect,
                });
            }
            start += self.0.len();
        }
        found
    }
}

/// The form characters are compared in: nothing for whitespace, otherwise
/// lowercase with full-width ASCII variants (U+FF01..U+FF5E) made ASCII.
fn fold(c: char) -> impl Iterator<Item = char> {
    let c = match c {
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        _ => c,
    };
    (!c.is_whitespace()).then(|| c.to_lowercase()).into_iter().flatten()
}
