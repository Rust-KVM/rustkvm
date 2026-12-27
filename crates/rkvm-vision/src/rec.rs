//! PP-OCR (CTC) text recognition: dictionary, decoding and long-line splitting.

/// Reads a PP-OCR character dictionary: one character per line.
pub fn load_dict(text: &str) -> Vec<String> {
    text.lines().map(|l| l.trim_end_matches('\r').to_string()).filter(|l| !l.is_empty()).collect()
}

/// Recognized text and where its characters sit in the recognizer input.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decoded {
    pub text: String,
    /// Mean probability of the characters.
    pub score: f32,
    /// Centre of each character of `text`, as a fraction of the input width.
    pub centers: Vec<f32>,
}

/// Greedy CTC decoding of `steps`×`classes` probabilities.
///
/// Class 0 is the CTC blank and class `i` is `dict[i - 1]`. PP-OCR models
/// trained with `use_space_char` have one class more than the dictionary,
/// the space, as the last class.
pub fn ctc_decode(probs: &[f32], steps: usize, classes: usize, dict: &[String]) -> Decoded {
    decode(probs, steps, classes, dict, |p| p)
}

/// [`ctc_decode`] on raw IEEE half-precision bits, as an FP16 model outputs
/// them. Softmax outputs are never negative, and non-negative halves order
/// like their bits, so only the winners are converted.
pub fn ctc_decode_f16(bits: &[u16], steps: usize, classes: usize, dict: &[String]) -> Decoded {
    decode(bits, steps, classes, dict, f16_to_f32)
}

fn decode<T: Copy + PartialOrd>(
    probs: &[T],
    steps: usize,
    classes: usize,
    dict: &[String],
    to_f32: impl Fn(T) -> f32,
) -> Decoded {
    let mut chars: Vec<(char, f32)> = Vec::new();
    let (mut score_sum, mut kept) = (0.0f32, 0usize);
    let mut prev = 0usize;
    // The run of steps showing the current class: its first step, and the
    // index of the first character it added.
    let (mut run_start, mut run_first) = (0usize, 0usize);
    for (t, step) in probs.chunks_exact(classes.max(1)).take(steps).enumerate() {
        let Some((best, &p)) =
            step.iter().enumerate().reduce(|acc, cur| if cur.1 > acc.1 { cur } else { acc })
        else {
            continue;
        };
        if best != prev {
            (run_start, run_first) = (t, chars.len());
            if best != 0 {
                if let Some(entry) = dict.get(best - 1) {
                    chars.extend(entry.chars().map(|c| (c, 0.0)));
                } else if best == dict.len() + 1 {
                    chars.push((' ', 0.0));
                }
                score_sum += to_f32(p);
                kept += 1;
            }
        }
        if best != 0 {
            let center = (run_start + t + 1) as f32 / 2.0 / steps as f32;
            chars[run_first..].iter_mut().for_each(|c| c.1 = center);
        }
        prev = best;
    }
    let ink = |c: &(char, f32)| !c.0.is_whitespace();
    let trimmed = match (chars.iter().position(ink), chars.iter().rposition(ink)) {
        (Some(first), Some(last)) => &chars[first..=last],
        _ => &[],
    };
    Decoded {
        text: trimmed.iter().map(|c| c.0).collect(),
        score: if kept == 0 { 0.0 } else { score_sum / kept as f32 },
        centers: trimmed.iter().map(|c| c.1).collect(),
    }
}

/// IEEE 754 half to single precision.
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x3ff);
    let magnitude = match (exp, mant) {
        (0, 0) => 0,
        (0, m) => {
            // Subnormal: m * 2^-24, renormalised around its leading one.
            let top = 31 - m.leading_zeros();
            ((top + 103) << 23) | ((m << (23 - top)) & 0x7f_ffff)
        }
        (0x1f, m) => 0x7f80_0000 | (m << 13),
        (e, m) => ((e + 112) << 23) | (m << 13),
    };
    f32::from_bits(sign | magnitude)
}

/// A horizontal slice of a text line, in columns of the line's crop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub start: usize,
    pub end: usize,
    /// The gap before this segment is wide enough to be a word space.
    pub space_before: bool,
}

/// Splits a line wider than the recognizer accepts into segments of at most
/// `max_width` columns, cutting at blank columns where possible so no
/// character is split. Gaps of at least `space_min` columns are word spaces.
pub fn split_line(blank: &[bool], max_width: usize, space_min: usize) -> Vec<Segment> {
    let n = blank.len();
    let max_width = max_width.max(1);
    let mut segments = Vec::new();
    let mut start = 0;
    let mut space_before = false;
    loop {
        while start < n && blank[start] {
            start += 1;
        }
        if start >= n {
            return segments;
        }
        if n - start <= max_width {
            segments.push(Segment { start, end: n, space_before });
            return segments;
        }
        let limit = start + max_width;
        let earliest = start + max_width / 2;
        match (earliest..=limit).rev().find(|&c| blank[c]) {
            Some(c) => {
                let mut gap_start = c;
                while gap_start > start && blank[gap_start - 1] {
                    gap_start -= 1;
                }
                let mut gap_end = c;
                while gap_end < n && blank[gap_end] {
                    gap_end += 1;
                }
                segments.push(Segment { start, end: gap_start, space_before });
                space_before = gap_end - gap_start >= space_min;
                start = gap_end;
            }
            None => {
                segments.push(Segment { start, end: limit, space_before });
                space_before = false;
                start = limit;
            }
        }
    }
}

/// The narrowest recognizer input width that fits `needed` columns, or the
/// widest one if none does. `widths` must be sorted ascending.
pub fn pick_width(widths: &[u32], needed: u32) -> Option<u32> {
    widths.iter().copied().find(|&w| w >= needed).or_else(|| widths.last().copied())
}
