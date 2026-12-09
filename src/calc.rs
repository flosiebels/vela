//! Inline calculator: `+ - * / % ^`, parentheses, unary minus. Recursive descent.

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    ops: u32,
}

impl Parser<'_> {
    fn peek(&mut self) -> Option<u8> {
        while self.s.get(self.i) == Some(&b' ') {
            self.i += 1;
        }
        self.s.get(self.i).copied()
    }

    /// Consumes the next byte if it is one of `set`.
    fn eat(&mut self, set: &[u8]) -> Option<u8> {
        let c = self.peek().filter(|c| set.contains(c))?;
        self.i += 1;
        self.ops += 1;
        Some(c)
    }

    fn expr(&mut self) -> Option<f64> {
        let mut v = self.term()?;
        while let Some(op) = self.eat(b"+-") {
            let r = self.term()?;
            v = if op == b'+' { v + r } else { v - r };
        }
        Some(v)
    }

    fn term(&mut self) -> Option<f64> {
        let mut v = self.unary()?;
        while let Some(op) = self.eat(b"*/%") {
            let r = self.unary()?;
            v = match op {
                b'*' => v * r,
                b'/' => v / r,
                _ => v % r,
            };
        }
        Some(v)
    }

    fn unary(&mut self) -> Option<f64> {
        if self.peek() == Some(b'-') {
            self.i += 1; // a sign, not an operator: "-5" alone is no calculation
            return Some(-self.unary()?);
        }
        let base = self.atom()?;
        match self.eat(b"^") {
            Some(_) => Some(base.powf(self.unary()?)), // right-associative
            None => Some(base),
        }
    }

    fn atom(&mut self) -> Option<f64> {
        if self.eat(b"(").is_some() {
            let v = self.expr()?;
            return self.eat(b")").map(|_| v);
        }
        self.peek()?;
        let start = self.i;
        while matches!(self.s.get(self.i), Some(b'0'..=b'9' | b'.' | b',')) {
            self.i += 1;
        }
        // A comma is a decimal separator too ("1,5").
        std::str::from_utf8(&self.s[start..self.i]).ok()?.replace(',', ".").parse().ok()
    }
}

/// Evaluates `s` if it is an arithmetic expression with at least one operator.
pub fn eval(s: &str) -> Option<String> {
    let mut p = Parser { s: s.as_bytes(), i: 0, ops: 0 };
    let v = p.expr()?;
    if p.peek().is_some() || p.ops == 0 || !v.is_finite() {
        return None;
    }
    let text = format!("{v:.10}");
    Some(text.trim_end_matches('0').trim_end_matches('.').to_string())
}

#[cfg(test)]
mod tests {
    use super::eval;

    #[test]
    fn evaluates() {
        let cases = [
            ("1+2", "3"),
            ("2 + 3 * 4", "14"),
            ("(2+3)*4", "20"),
            ("10/4", "2.5"),
            ("2^10", "1024"),
            ("2^3^2", "512"),
            ("-2^2", "-4"),
            ("-(3-5)", "2"),
            ("1,5 * 2", "3"),
            ("0.1+0.2", "0.3"),
            ("7 % 4", "3"),
            ("100*1.19", "119"),
        ];
        for (input, want) in cases {
            assert_eq!(eval(input).as_deref(), Some(want), "{input}");
        }
    }

    #[test]
    fn rejects() {
        for input in ["", "42", "safari", "1+", "(1+2", "1/0", "2 3", "1+a", "-5"] {
            assert_eq!(eval(input), None, "{input}");
        }
    }
}
