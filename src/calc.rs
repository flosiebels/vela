//! Inline calculator. Arithmetic with `+ - * / % ^ !`, parentheses, functions and
//! constants; percentages ("120 + 19%", "20% of 80"); and conversions
//! ("5 km in mi", "72 f in c", "255 in hex"). Recursive descent.

use std::f64::consts::{E, PI, TAU};

struct Parser {
    s: Vec<char>,
    i: usize,
    ops: u32,      // operators and function calls seen: without one, the text is no calculation
    depth: u32,    // how many parentheses, signs and powers deep it is
    plain: usize,  // up to here points and commas are part of no number (see `number`)
    listed: u32,   // how many functions deep it is among arguments
    english: bool, // numbers are written the English way: "1,000" is a thousand
}

/// How deep a calculation may go. Nobody writes one that goes this far, and one that goes much
/// further, as a pasted text of nothing but parentheses does, would not fit on the stack.
const DEEPEST: u32 = 200;

/// Words that multiply: "20% of 80".
const OF: [&str; 8] = ["of", "von", "de", "di", "van", "av", "af", "x"];

impl Parser {
    fn new(text: &str, english: bool) -> Parser {
        Parser { s: text.chars().collect(), i: 0, ops: 0, depth: 0, plain: 0, listed: 0, english }
    }

    fn peek(&mut self) -> Option<char> {
        while self.s.get(self.i) == Some(&' ') {
            self.i += 1;
        }
        self.s.get(self.i).copied()
    }

    /// The word that starts at `from`, without taking it.
    fn word_at(&self, from: usize) -> String {
        self.s[from..].iter().take_while(|c| c.is_alphabetic()).collect()
    }

    /// Whether a value starts at `from`, as opposed to an operator or the end.
    fn value_ahead(&self, from: usize) -> bool {
        let from = from + self.s[from..].iter().take_while(|c| **c == ' ').count();
        match self.s.get(from) {
            Some(c) if c.is_ascii_digit() || "(.√π".contains(*c) => true,
            Some(c) if c.is_alphabetic() => !OF.contains(&self.word_at(from).as_str()) && self.word_at(from) != "mod",
            _ => false,
        }
    }

    fn expr(&mut self) -> Option<f64> {
        let mut v = self.term()?.0;
        while let Some(op) = self.peek().filter(|c| "+-−".contains(*c)) {
            self.i += 1;
            self.ops += 1;
            let (r, percent) = self.term()?;
            let r = if percent { v * r } else { r }; // "120 + 19%" adds 19 % of the 120
            let sum = if op == '+' { v + r } else { v - r };
            // What is left of two numbers that cancel is what they were not exact by: "0.1 + 0.2 - 0.3" is 0.
            // Whole numbers are exact, and so is what is left of them.
            let exact = v.fract() == 0.0 && r.fract() == 0.0;
            v = if !exact && sum.abs() < 1e-15 * v.abs().max(r.abs()) { 0.0 } else { sum };
        }
        Some(v)
    }

    /// A product, and whether it is nothing but a percentage.
    fn term(&mut self) -> Option<(f64, bool)> {
        let (mut v, mut percent) = self.unary()?;
        loop {
            let at = self.i;
            let op = match self.peek() {
                Some('*' | '×' | '·') => '*',
                Some('/' | '÷' | ':') => '/',
                Some('%') => '%',
                Some('(' | 'π' | '√') => ' ', // "2(3+4)", "2π": multiplied without a sign
                Some(c) if c.is_alphabetic() => match self.word_at(self.i).as_str() {
                    "mod" => '%',
                    word if OF.contains(&word) => '*',
                    _ => ' ',
                },
                _ => break,
            };
            self.i += match op {
                ' ' => 0,
                _ if self.s[self.i].is_alphabetic() => self.word_at(self.i).chars().count(),
                _ => 1,
            };
            let Some((r, _)) = self.unary() else {
                self.i = at; // not a value after all: whatever is left decides
                if op == ' ' {
                    break;
                }
                return None;
            };
            self.ops += 1;
            percent = false;
            v = match op {
                '/' => v / r,
                '%' => v % r,
                _ => v * r,
            };
        }
        Some((v, percent))
    }

    fn unary(&mut self) -> Option<(f64, bool)> {
        self.depth += 1;
        let value = if self.depth > DEEPEST { None } else { self.signed() };
        self.depth -= 1;
        value
    }

    fn signed(&mut self) -> Option<(f64, bool)> {
        match self.peek()? {
            '-' | '−' => {
                self.i += 1; // a sign, not an operator: "-5" alone is no calculation
                let (v, percent) = self.unary()?;
                return Some((-v, percent));
            }
            '√' => {
                self.i += 1;
                self.ops += 1;
                return Some((self.unary()?.0.sqrt(), false));
            }
            _ => {}
        }
        let (base, percent) = self.postfix()?;
        let power = match (self.peek(), self.s.get(self.i + 1)) {
            (Some('^'), _) => 1,
            (Some('*'), Some('*')) => 2,
            _ => return Some((base, percent)),
        };
        self.i += power;
        self.ops += 1;
        Some((base.powf(self.unary()?.0), false)) // right-associative
    }

    /// A value and what may follow it directly: `!`, `%`, `°`, `²`.
    fn postfix(&mut self) -> Option<(f64, bool)> {
        let (mut v, mut percent) = (self.atom()?, false);
        loop {
            v = match self.peek() {
                Some('!') if v >= 0.0 && v <= 170.0 && v.fract() == 0.0 => (1..=v as u64).map(|n| n as f64).product(),
                // Degrees, as an angle is given in them. Before "C" and "F" the sign is part of a unit.
                Some('°') if !matches!(self.word_at(self.i + 1).as_str(), "c" | "f") => v.to_radians(),
                Some('²') => v * v,
                Some('³') => v * v * v,
                // Between two values `%` is the remainder: "7 % 4".
                Some('%') if !self.value_ahead(self.i + 1) => {
                    percent = true;
                    v / 100.0
                }
                _ => return Some((v, percent)),
            };
            self.i += 1;
            self.ops += 1;
        }
    }

    fn atom(&mut self) -> Option<f64> {
        match self.peek()? {
            '(' => {
                self.i += 1;
                let v = self.expr()?;
                (self.peek()? == ')').then(|| self.i += 1)?;
                Some(v)
            }
            'π' => {
                self.i += 1;
                Some(PI)
            }
            c if c.is_ascii_digit() || c == '.' || c == ',' => self.number(),
            c if c.is_alphabetic() => {
                let word = self.word_at(self.i);
                self.i += word.chars().count();
                match word.as_str() {
                    "pi" => return Some(PI),
                    "tau" => return Some(TAU),
                    "e" => return Some(E),
                    _ => {}
                }
                // A function: its arguments in parentheses, separated by `;` or by `, `.
                (self.peek()? == '(').then(|| self.i += 1)?;
                self.listed += 1;
                let mut arguments = vec![self.expr()?];
                while matches!(self.peek(), Some(';' | ',')) {
                    self.i += 1;
                    arguments.push(self.expr()?);
                }
                self.listed -= 1;
                (self.peek()? == ')').then(|| self.i += 1)?;
                self.ops += 1;
                let x = arguments[0];
                // π is not exactly π, so the sine of it is not exactly 0: what is as small as that difference is 0.
                let round = |y: f64| if y.abs() < 4e-16 * x.abs().max(1.0) { 0.0 } else { y };
                Some(match (word.as_str(), arguments.len()) {
                    ("sqrt" | "wurzel", 1) => x.sqrt(),
                    ("cbrt", 1) => x.cbrt(),
                    ("abs", 1) => x.abs(),
                    ("round", 1) => x.round(),
                    ("floor", 1) => x.floor(),
                    ("ceil", 1) => x.ceil(),
                    ("sin", 1) => round(x.sin()),
                    ("cos", 1) => round(x.cos()),
                    ("tan", 1) => round(x.tan()),
                    ("asin", 1) => x.asin(),
                    ("acos", 1) => x.acos(),
                    ("atan", 1) => x.atan(),
                    ("ln", 1) => x.ln(),
                    ("log" | "lg", 1) => x.log10(),
                    ("log", 2) => x.log(arguments[1]),
                    ("exp", 1) => x.exp(),
                    ("round", 2) => (x * 10f64.powf(arguments[1])).round() / 10f64.powf(arguments[1]),
                    ("min", _) => arguments.iter().copied().fold(f64::INFINITY, f64::min),
                    ("max", _) => arguments.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    _ => return None,
                })
            }
            _ => None,
        }
    }

    /// A number: "1.5", "1,5", "1.000.000", "1,000.50", "2.5e-3", "0xff", "0b1010".
    fn number(&mut self) -> Option<f64> {
        let radix = match (self.s[self.i], self.s.get(self.i + 1)) {
            ('0', Some('x')) => 16,
            ('0', Some('b')) => 2,
            _ => 10,
        };
        if radix != 10 && self.s.get(self.i + 2).is_some_and(|c| c.is_digit(radix)) {
            let digits: String = self.s[self.i + 2..].iter().take_while(|c| c.is_digit(radix)).collect();
            self.i += 2 + digits.len();
            return u64::from_str_radix(&digits, radix).ok().map(|v| v as f64);
        }
        let (start, mut end) = (self.i, self.i);
        // A point or comma belongs to the number only between two digits, so "max(1, 5)" has two arguments.
        while let Some(c) = self.s.get(end) {
            let digit = |at: usize| self.s.get(at).is_some_and(char::is_ascii_digit);
            if !(c.is_ascii_digit() || matches!(c, '.' | ',') && end >= self.plain && digit(end + 1) && (end == start || digit(end - 1))) {
                break;
            }
            end += 1;
        }
        let run: String = self.s[start..end].iter().collect();
        let (mut text, taken, plain) = written(&run, self.english, self.english && self.listed > 0);
        (self.i, self.plain) = (start + taken, self.plain.max(start + plain));
        // "1e6", "2.5e-3": an exponent, if digits follow. Otherwise the `e` is Euler's number.
        let signed = matches!(self.s.get(self.i + 1), Some('+' | '-')) as usize;
        if self.s.get(self.i) == Some(&'e') && self.s.get(self.i + 1 + signed).is_some_and(char::is_ascii_digit) {
            let exponent: String = self.s[self.i..].iter().enumerate().take_while(|(at, c)| *at <= signed || c.is_ascii_digit()).map(|(_, c)| *c).collect();
            self.i += exponent.len();
            text.push_str(&exponent);
        }
        text.parse().ok()
    }
}

/// What a run of digits with points and commas between them says, as a number is written here
/// ("1.000,50" is "1000.50"), and how much of the run that number is. Of two kinds of marks the
/// last one is the decimal one, and a mark that repeats groups thousands: one to three digits,
/// then three at a time. A single mark is the decimal one, except, written the English way, a
/// comma that groups thousands; and `listed`, among the arguments of a function written the
/// English way, any other comma is what separates them: "max(10,20)". What is no number that
/// way ends at a comma: "3.14159,2" is 3.14159 and then 2, and "1,2.5" is 1 and then 2.5,
/// as the arguments of a function are. And where one mark repeats without grouping
/// thousands, as in "max(1,5,3)", it is no part of any number: the third thing told is how
/// much of the run that goes for.
fn written(run: &str, english: bool, listed: bool) -> (String, usize, usize) {
    let grouped = |text: &str, mark: char| {
        let mut groups = text.split(mark);
        groups.next().is_some_and(|first| (1..=3).contains(&first.len())) && groups.all(|group| group.len() == 3)
    };
    // The decimal mark of a run, if it has one, and whether the run is a number at all.
    // Only digits, points and commas are in a run, so a byte is a character.
    let judged = |run: &str| {
        let (points, commas) = (run.matches('.').count(), run.matches(',').count());
        let last = run.rfind(['.', ',']).map(|at| (at, run.as_bytes()[at] as char));
        match (points, commas, last) {
            (0, 0, _) | (_, _, None) => (None, true),
            (1, 0, _) => (Some('.'), true),
            (0, 1, _) if english && grouped(run, ',') && !run.starts_with('0') => (None, true),
            (0, 1, _) if listed => (None, false),
            (0, 1, _) => (Some(','), true),
            (0, _, _) => (None, grouped(run, ',')),
            (_, 0, _) => (None, grouped(run, '.')),
            // Nobody who writes "1,000.5" writes a comma after the point: "2.567,2" is two numbers there.
            (_, _, Some((_, ','))) if english => (None, false),
            (_, _, Some((at, decimal))) => (Some(decimal), run.matches(decimal).count() == 1 && grouped(&run[..at], if decimal == '.' { ',' } else { '.' })),
        }
    };
    let mut run = run;
    loop {
        let (decimal, right) = judged(run);
        if right {
            let text = run.chars().filter(|c| c.is_ascii_digit() || Some(*c) == decimal).map(|c| if c.is_ascii_digit() { c } else { '.' }).collect();
            return (text, run.len(), 0);
        }
        let both = |part: &str| part.contains('.') && part.contains(',');
        let Some(first) = run.find(['.', ',']) else { return (run.to_string(), run.len(), 0) };
        if !both(run) {
            return (run[..first].to_string(), first, run.len());
        }
        // Of two kinds of marks, a comma is between two numbers then: the one after the longest
        // number written with both, "1,000.5" in "1,000.5,2", or else the first comma.
        let commas = run.match_indices(',').map(|(at, _)| at);
        let whole = commas.clone().rev().find(|at| both(&run[..*at]) && judged(&run[..*at]).1);
        run = &run[..whole.or(commas.clone().next()).unwrap_or(first)];
    }
}

/// Units by what they measure: every spelling, and how many of the first unit of its group one is.
/// The first spelling is the one shown.
#[rustfmt::skip]
const UNITS: [(u8, &[&str], f64); 63] = [
    (0, &["m", "meter", "metre", "meters"], 1.0), (0, &["mm"], 0.001), (0, &["cm"], 0.01), (0, &["km"], 1000.0),
    (0, &["in", "inch", "inches", "zoll", "\""], 0.0254), (0, &["ft", "foot", "feet", "fuß", "'"], 0.3048), (0, &["yd", "yard", "yards"], 0.9144),
    (0, &["mi", "mile", "miles", "meile", "meilen"], 1609.344), (0, &["nmi"], 1852.0),
    (1, &["kg", "kilo"], 1.0), (1, &["mg"], 1e-6), (1, &["g", "gramm", "gram", "grams"], 0.001), (1, &["t", "tonne", "tonnen", "tonnes"], 1000.0),
    (1, &["oz", "ounce", "ounces", "unze", "unzen"], 0.028349523125), (1, &["lb", "lbs", "pound", "pounds", "pfund"], 0.45359237), (1, &["st", "stone"], 6.35029318),
    (2, &["l", "liter", "litre", "liters", "litres"], 1.0), (2, &["ml"], 0.001), (2, &["cl"], 0.01), (2, &["gal", "gallon", "gallons", "gallone", "gallonen"], 3.785411784),
    (2, &["floz"], 0.0295735295625), (2, &["cup", "cups"], 0.2365882365), (2, &["pt", "pint", "pints"], 0.473176473),
    (3, &["s", "sec", "secs", "second", "seconds", "sekunde", "sekunden"], 1.0), (3, &["ms"], 0.001), (3, &["min", "mins", "minute", "minutes", "minuten"], 60.0),
    (3, &["h", "hr", "hrs", "hour", "hours", "std", "stunde", "stunden"], 3600.0), (3, &["d", "day", "days", "tag", "tage"], 86400.0),
    (3, &["weeks", "w", "week", "woche", "wochen"], 604800.0), (3, &["years", "y", "yr", "year", "jahr", "jahre"], 31557600.0),
    (4, &["B", "b", "byte", "bytes"], 1.0), (4, &["bit", "bits"], 0.125), (4, &["kB", "kb"], 1e3), (4, &["MB", "mb"], 1e6), (4, &["GB", "gb"], 1e9), (4, &["TB", "tb"], 1e12),
    (4, &["KiB", "kib"], 1024.0), (4, &["MiB", "mib"], 1048576.0), (4, &["GiB", "gib"], 1073741824.0), (4, &["TiB", "tib"], 1099511627776.0),
    (5, &["m/s"], 1.0), (5, &["km/h", "kmh", "kph"], 1.0 / 3.6), (5, &["mph"], 0.44704), (5, &["kn", "knot", "knots", "knoten"], 1852.0 / 3600.0),
    (6, &["m²", "m2", "qm"], 1.0), (6, &["cm²", "cm2"], 1e-4), (6, &["km²", "km2"], 1e6), (6, &["ha", "hektar", "hectare", "hectares"], 1e4),
    (6, &["ft²", "ft2", "sqft"], 0.09290304), (6, &["acres", "acre"], 4046.8564224),
    (7, &["K", "k", "kelvin"], 1.0), (7, &["°C", "c", "°c", "celsius"], 1.0), (7, &["°F", "f", "°f", "fahrenheit"], 5.0 / 9.0),
    (8, &["J", "j", "joule"], 1.0), (8, &["kJ", "kj"], 1e3), (8, &["cal"], 4.184), (8, &["kcal"], 4184.0), (8, &["Wh", "wh"], 3600.0), (8, &["kWh", "kwh"], 3.6e6),
    (9, &["W", "w", "watt"], 1.0), (9, &["kW", "kw"], 1e3), (9, &["PS", "ps"], 735.49875), (9, &["hp"], 745.699_871_582_270_2),
];

/// What a temperature in a unit lies above absolute zero at its own zero, in that unit: 0 °C is 273.15 degrees up.
fn zero(unit: &str) -> f64 {
    match unit {
        "°C" => 273.15,
        "°F" => 459.67,
        _ => 0.0,
    }
}

fn unit(name: &str, group: Option<u8>) -> Option<(u8, &'static str, f64)> {
    let known = UNITS.iter().find(|(kind, names, _)| names.contains(&name) && group.is_none_or(|group| group == *kind))?;
    Some((known.0, known.1[0], known.2))
}

/// "5 km in mi", "(3+4) ft to m", "255 in hex": `left` in the unit or number system `target`.
fn convert(left: &str, target: &str, english: bool) -> Option<String> {
    let mut p = Parser::new(left, english);
    let v = p.expr().filter(|v| v.is_finite())?;
    p.peek();
    let from: String = p.s[p.i..].iter().collect();
    let whole = (from.is_empty() && v >= 0.0 && v.fract() == 0.0 && v < 1e15).then_some(v as u64);
    match (target, whole) {
        ("hex", Some(v)) => return Some(format!("0x{v:X}")),
        ("bin" | "binary" | "binär", Some(v)) => return Some(format!("0b{v:b}")),
        ("oct", Some(v)) => return Some(format!("0o{v:o}")),
        ("dec", Some(v)) if p.ops == 0 && left.trim().starts_with('0') => return Some(v.to_string()), // "0xff in dec"
        _ => {}
    }
    // The same spelling can be two units ("w" is watts and weeks): the pair has to measure the same thing.
    let (to, from) = UNITS.iter().filter(|known| known.1.contains(&target)).find_map(|known| Some(((known.0, known.1[0], known.2), unit(from.trim(), Some(known.0))?)))?;
    let base = (v + zero(from.1)) * from.2;
    Some(format!("{} {}", shown(base / to.2 - zero(to.1), 6), to.1))
}

/// `v` with at most `digits` decimals, and never more digits than a number can hold: no
/// "0.30000000000000004". A small one has more decimals, so that six of its digits are left
/// that say something: "0.000000621371", not "0.000001".
fn shown(v: f64, digits: usize) -> String {
    let trimmed = |text: &str| if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text.to_string() };
    if v != 0.0 && (v.abs() >= 1e15 || v.abs() < 1e-9) {
        if v.fract() == 0.0 && v.abs() < 9e15 {
            return format!("{v:.0}"); // a whole number that is still exact to the last digit
        }
        let text = format!("{v:.*e}", (digits + 4).min(14));
        return text.split_once('e').map_or(text.clone(), |(digits, exponent)| format!("{}e{exponent}", trimmed(digits)));
    }
    let size = if v == 0.0 { 0 } else { v.abs().log10().floor() as i32 }; // 0 for 1 to 9, -3 for 0.001
    let decimals = if size < 0 { digits.max(5 + -size as usize) } else { digits.min((14 - size).max(0) as usize) };
    let text = trimmed(&format!("{v:.decimals$}"));
    if text == "-0" { "0".into() } else { text }
}

/// What `s` comes to, if it is a calculation or a conversion. A lone number or word is neither.
/// `english` says how its numbers are written: with a comma for thousands, "1,000", where
/// other languages take a single comma for the decimal one. "1,5" is one and a half in both.
pub fn eval(s: &str, english: bool) -> Option<String> {
    let text = s.trim().to_lowercase();
    for word in [" in ", " to ", " as ", " -> ", " → ", " nach ", " zu ", " en ", " a "] {
        if let Some(result) = text.rsplit_once(word).and_then(|(left, target)| convert(left, target.trim(), english)) {
            return Some(result);
        }
    }
    let mut p = Parser::new(&text, english);
    let v = p.expr()?;
    if p.peek().is_some() || p.ops == 0 || !v.is_finite() {
        return None;
    }
    Some(shown(v, 10))
}

#[cfg(test)]
mod tests {
    /// As every language but English writes numbers.
    fn eval(text: &str) -> Option<String> {
        super::eval(text, false)
    }

    #[test]
    fn evaluates() {
        let cases = [
            ("1+2", "3"),
            ("2 + 3 * 4", "14"),
            ("(2+3)*4", "20"),
            ("10/4", "2.5"),
            ("2^10", "1024"),
            ("2**10", "1024"),
            ("2^3^2", "512"),
            ("-2^2", "-4"),
            ("-(3-5)", "2"),
            ("1,5 * 2", "3"),
            ("0.1+0.2", "0.3"),
            ("7 % 4", "3"),
            ("7 mod 4", "3"),
            ("100*1.19", "119"),
            ("3 × 4 ÷ 2", "6"),
            ("2(3+4)", "14"),
            ("2pi", "6.2831853072"),
            ("sqrt(16) + 1", "5"),
            ("√16", "4"),
            ("5!", "120"),
            ("max(1; 5; 3)", "5"),
            ("min(4, 2)", "2"),
            ("round(2.567; 2)", "2.57"),
            ("sin(90°)", "1"),
            ("ln(e)", "1"),
            ("log(1000)", "3"),
            ("1.000.000 / 4", "250000"),
            ("1,000.50 + 1", "1001.5"),
            ("1e3 + 1", "1001"),
            ("0xff + 1", "256"),
            ("120 + 19%", "142.8"),
            ("200 - 10%", "180"),
            ("20% of 80", "16"),
            ("15 % von 200", "30"),
            ("50%", "0.5"),
            ("3²", "9"),
            // Nothing is left of what cancels, or of what is as small as π is inexact.
            ("0.1+0.2-0.3", "0"),
            ("sqrt(2)^2-2", "0"),
            ("sin(pi)", "0"),
            ("cos(90°)", "0"),
            ("tan(pi)", "0"),
            ("1e-20*2", "2e-20"),
            ("1.15*100-115", "0"),
            // What is left of numbers that are exact is left.
            ("100000000000001-100000000000000", "1"),
            ("99999999999999.5-99999999999999", "0.5"),
            ("1700000000000000-1699999999999990", "10"),
            ("1e14+1-1e14", "1"),
            ("9007199254740992-9007199254740991", "1"),
            ("1000000.5-1000000.25", "0.25"),
            // No more digits than a number holds.
            ("1000000.1+0.2", "1000000.3"),
            ("1e9+0.1", "1000000000.1"),
            ("2e9/3", "666666666.666667"),
            ("2^70", "1.18059162071741e21"),
            ("1/30000000", "0.0000000333333"),
            // Arguments without a space after the comma, where they can be told from one number.
            ("max(1,5,3)", "5"),
            ("min(4,2,8)", "2"),
            ("round(3.14159,2)", "3.14"),
            ("max(1.000.000, 5)", "1000000"),
            ("1.000,5 + 1", "1001.5"),
            (".5 + ,5", "1"),
            ("1e15+1", "1000000000000001"),
            ("2^53", "9.00719925474099e15"),
        ];
        for (input, want) in cases {
            assert_eq!(eval(input).as_deref(), Some(want), "{input}");
        }
        // A comma before three digits: thousands in English, a decimal comma elsewhere.
        for (input, english, other) in [("1,000+1", "1001", "2"), ("2,500*2", "5000", "5"), ("12,345+0", "12345", "12.345"), ("1,5*2", "3", "3"), ("0,500*2", "1", "1"), ("1,000,000+1", "1000001", "1000001")] {
            assert_eq!((super::eval(input, true).as_deref(), eval(input).as_deref()), (Some(english), Some(other)), "{input}");
        }
        // Between the arguments of a function a comma separates them in English, unless it groups thousands.
        for (input, english, other) in [("max(10,20)", "20", "10.2"), ("max(1,000, 5)", "1000", "5"), ("round(2.567,2)", "2.57", "2567"), ("min(1,5) + 1,5", "2.5", "3"), ("max(1,2.5)", "2.5", "2.5"), ("max(1,2,3.5)", "3.5", "3.5"), ("max(1,2.5,3)", "3", "3"), ("min(10,20,30.5)", "10", "10"), ("max(1.5,2.5)", "2.5", "2.5"), ("max(1,000.5,2)", "1000.5", "1000.5"), ("max(1.000,5,3)", "5", "1000.5")] {
            assert_eq!((super::eval(input, true).as_deref(), eval(input).as_deref()), (Some(english), Some(other)), "{input}");
        }
        assert_eq!((super::eval("1.000,5+1", true), eval("1.000,5+1").as_deref()), (None, Some("1001.5")));
        // Deeper than anybody writes: no calculation, and no crash either.
        assert_eq!(eval(&format!("{}1{}+1", "(".repeat(150), ")".repeat(150))).as_deref(), Some("2"));
        assert_eq!(eval(&format!("{}1+1", "(".repeat(100_000))), None);
        assert_eq!(eval(&format!("{}1+1", "-".repeat(100_000))), None);
    }

    #[test]
    fn converts() {
        let cases = [
            ("5 km in mi", "3.106856 mi"),
            ("1 mile to km", "1.609344 km"),
            ("72 f in c", "22.222222 °C"),
            ("100 c in f", "212 °F"),
            ("0 c in k", "273.15 K"),
            ("2 h in min", "120 min"),
            ("1 gb in mb", "1000 MB"),
            ("(1+1) kg in g", "2000 g"),
            ("6 ft in cm", "182.88 cm"),
            ("12 in in cm", "30.48 cm"),
            ("100 km/h in mph", "62.137119 mph"),
            ("2 w in d", "14 d"),
            ("1 kw in w", "1000 W"),
            ("255 in hex", "0xFF"),
            ("5 in bin", "0b101"),
            ("0xff in dec", "255"),
            ("1,5 l in ml", "1500 ml"),
            ("72 °F in °C", "22.222222 °C"),
            ("20 °c in k", "293.15 K"),
            ("100 hp in kw", "74.569987 kW"),
            ("100 ps in kw", "73.549875 kW"),
            // Small results keep digits that say something.
            ("1 b in gb", "0.000000001 GB"),
            ("1 mm in mi", "0.000000621371 mi"),
            ("1 ms in d", "0.0000000115741 d"),
            ("1 mg in t", "1e-9 t"),
        ];
        for (input, want) in cases {
            assert_eq!(eval(input).as_deref(), Some(want), "{input}");
        }
    }

    #[test]
    fn rejects() {
        let inputs = ["", "42", "safari", "1+", "(1+2", "1/0", "2 3", "1+a", "-5", "e", "pi", "tan", "min", "max(", "x", "3d", "word in pages", "5 km in kg", "5 in cm", "c in f", "notes to self", "1.2.3*2", "1.5.5+1"];
        for input in inputs {
            assert_eq!(eval(input), None, "{input}");
        }
    }
}
