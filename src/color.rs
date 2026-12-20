//! Strict, offline sRGB conversions. Only explicit CSS colors should win over a file or app.
use gpui::{Hsla, hsla, rgb};

fn luminance(color: Hsla) -> f32 {
    let c = color.to_rgb();
    let linear = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
}

// Keep the source swatch exact. Only adjust the foreground lightness when
// the color would disappear against a tinted widget or a transport icon.
pub fn readable(value: u32, dark: bool) -> Hsla {
    let mut color = Hsla::from(rgb(value));
    let visible = |color| if dark { luminance(color) >= 0.43 } else { luminance(color) <= 0.12 };
    if visible(color) { return color; }
    let mut end = if dark { 1.0 } else { 0.0 };
    let mut start = color.l;
    for _ in 0..8 {
        color.l = (start + end) / 2.0;
        if visible(color) { end = color.l; } else { start = color.l; }
    }
    color.l = end;
    color
}

pub fn hex(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('#')?;
    if !matches!(digits.len(), 3 | 6) || !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    Some(if digits.len() == 3 {
        // #abc expands to #aabbcc.
        ((value & 0xf00) << 8 | (value & 0xf0) << 4 | value & 0xf) * 17
    } else {
        value
    })
}

#[derive(Clone, Debug)]
pub struct Color {
    pub rgb: u32,
    pub formats: [String; 3],
    pub preferred: usize,
}

impl Color {
    pub fn parse(query: &str) -> Option<Self> {
        let (rgb24, preferred) = if let Some(value) = hex(query) {
            (value, 1)
        } else {
            let (name, args) = query.strip_suffix(')')?.split_once('(')?;
            let mut args = args.split(',').map(str::trim);
            let (a, b, c) = (args.next()?, args.next()?, args.next()?);
            if args.next().is_some() {
                return None;
            }
            let value = if name.eq_ignore_ascii_case("rgb") {
                u32::from_be_bytes([0, a.parse().ok()?, b.parse().ok()?, c.parse().ok()?])
            } else if name.eq_ignore_ascii_case("hsl") {
                let fraction = |s: &str| s.strip_suffix('%')?.parse::<f32>().ok().filter(|v| (0.0..=100.0).contains(v)).map(|v| v / 100.0);
                let hue = a.parse::<f32>().ok().filter(|v| v.is_finite())?.rem_euclid(360.0);
                let color = hsla(hue / 360.0, fraction(b)?, fraction(c)?, 1.0).to_rgb();
                let byte = |v: f32| (v * 255.0).round() as u8;
                u32::from_be_bytes([0, byte(color.r), byte(color.g), byte(color.b)])
            } else {
                return None;
            };
            (value, 0)
        };
        let [_, r, g, b] = rgb24.to_be_bytes();
        let hsl = Hsla::from(rgb(rgb24));
        let short = |n: f32| format!("{n:.1}").trim_end_matches('0').trim_end_matches('.').to_string();
        let formats = [
            format!("#{rgb24:06X}"),
            format!("rgb({r}, {g}, {b})"),
            format!("hsl({}, {}%, {}%)", short(hsl.h * 360.0), short(hsl.s * 100.0), short(hsl.l * 100.0)),
        ];
        Some(Self { rgb: rgb24, formats, preferred })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_accents_keep_their_hue_and_contrast_on_both_surfaces() {
        for value in [0x000000, 0xffffff, 0x888888, 0xff0000, 0xffff00, 0x00ff00, 0x0000ff, 0xff00ff, 0x123456] {
            for dark in [false, true] {
                let source = Hsla::from(rgb(value));
                let ink = readable(value, dark);
                assert_eq!((source.h, source.s), (ink.h, ink.s));
                let surface = Hsla::from(rgb(if dark { 0x202021 } else { 0xfafafa })).blend(ink.opacity(if dark { 0.13 } else { 0.08 }));
                let (a, b) = (luminance(ink), luminance(surface));
                assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5, "#{value:06X} dark={dark}");
            }
        }
        assert_eq!(readable(0x091155, false), Hsla::from(rgb(0x091155)));
    }

    #[test]
    fn converts_explicit_css_colors_only() {
        let blue = Color::parse("#39C").unwrap();
        assert_eq!(blue.formats, ["#3399CC", "rgb(51, 153, 204)", "hsl(200, 60%, 50%)"]);
        for format in blue.formats {
            assert_eq!(Color::parse(&format).unwrap().rgb, 0x3399cc);
        }
        assert_eq!(Color::parse("HSL(-120, 100%, 50%)").unwrap().rgb, 0x0000ff);
        assert_eq!(Color::parse("rgb(255,255,255)").unwrap().formats[2], "hsl(0, 0%, 100%)");
        for bad in ["abc", "facade", "#abcde", "#12345678", "rgb(1,2,3,4)", "rgb(0,0,256)", "hsl(NaN,50%,20%)", "hsl(0,120%,90%)"] {
            assert!(Color::parse(bad).is_none(), "{bad}");
        }
    }
}
