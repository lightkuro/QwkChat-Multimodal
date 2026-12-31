//! The small tools: a calculator and a clock. Both work here, on this PC, and touch nothing else.

/// A whole number while that's exact, otherwise a decimal one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Num {
    Int(i128),
    Real(f64),
}

impl Num {
    fn f(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Real(x) => x,
        }
    }

    fn show(self) -> String {
        match self {
            Num::Int(i) => i.to_string(),
            Num::Real(x) if x == 0.0 => "0".into(),
            Num::Real(x) if x.abs() >= 1e15 || x.abs() < 1e-6 => {
                let t = format!("{x:.11e}");
                let (m, e) = t.split_once('e').unwrap_or((&t, "0"));
                let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.') } else { m };
                format!("{m}e{e}")
            }
            Num::Real(x) => {
                // 12 significant digits: what a decimal calculation can promise
                let whole = x.abs().log10().floor() as i32 + 1;
                let t = format!("{x:.*}", (12 - whole).max(0) as usize);
                if t.contains('.') { t.trim_end_matches('0').trim_end_matches('.').to_string() } else { t }
            }
        }
    }
}

const FUNCS: &str = "sqrt, cbrt, abs, round, floor, ceil, exp, ln, log (base 10, or log(x, base)), sin, cos, tan, asin, acos, atan (radians), deg, rad, min, max, mod, gcd, lcm";

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
    depth: u32,
}

impl Parser<'_> {
    fn peek(&mut self) -> u8 {
        while self.s.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
        self.s.get(self.at).copied().unwrap_or(0)
    }

    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == c;
        self.at += hit as usize;
        hit
    }

    fn sum(&mut self) -> Result<Num, String> {
        self.depth += 1;
        if self.depth > 100 {
            return Err("it has too many nested parts".into());
        }
        let mut a = self.product()?;
        loop {
            let c = self.peek();
            if c != b'+' && c != b'-' {
                break;
            }
            self.at += 1;
            let b = self.product()?;
            a = match (a, b) {
                (Num::Int(x), Num::Int(y)) => (if c == b'+' { x.checked_add(y) } else { x.checked_sub(y) }).map(Num::Int).unwrap_or(Num::Real(if c == b'+' { a.f() + b.f() } else { a.f() - b.f() })),
                _ => Num::Real(if c == b'+' { a.f() + b.f() } else { a.f() - b.f() }),
            };
        }
        self.depth -= 1;
        Ok(a)
    }

    fn product(&mut self) -> Result<Num, String> {
        let mut a = self.unary()?;
        loop {
            match self.peek() {
                b'*' => {
                    self.at += 1;
                    let b = self.unary()?;
                    a = times(a, b);
                }
                b'/' => {
                    self.at += 1;
                    let b = self.unary()?;
                    if b.f() == 0.0 {
                        return Err("it divides by zero".into());
                    }
                    a = match (a, b) {
                        (Num::Int(x), Num::Int(y)) if x % y == 0 => Num::Int(x / y),
                        _ => Num::Real(a.f() / b.f()),
                    };
                }
                // 2(3+4), 2pi: written side by side means times
                c if c == b'(' || c.is_ascii_alphabetic() => {
                    let b = self.unary()?;
                    a = times(a, b);
                }
                _ => return Ok(a),
            }
        }
    }

    fn unary(&mut self) -> Result<Num, String> {
        self.depth += 1;
        if self.depth > 100 {
            return Err("it has too many nested parts".into());
        }
        let r = if self.eat(b'-') {
            match self.unary()? {
                Num::Int(i) => Ok(i.checked_neg().map(Num::Int).unwrap_or(Num::Real(-(i as f64)))),
                Num::Real(x) => Ok(Num::Real(-x)),
            }
        } else if self.eat(b'+') {
            self.unary()
        } else {
            self.power()
        };
        self.depth -= 1;
        r
    }

    fn power(&mut self) -> Result<Num, String> {
        let mut a = self.atom()?;
        loop {
            if self.eat(b'!') {
                let Num::Int(n @ 0..=170) = a else { return Err("! takes a whole number from 0 to 170".into()) };
                a = (1..=n).try_fold(1i128, i128::checked_mul).map(Num::Int).unwrap_or_else(|| Num::Real((1..=n).map(|k| k as f64).product()));
            } else if self.eat(b'%') {
                // (a remainder is mod(a, b): "%" here always means per cent)
                a = Num::Real(a.f() / 100.0);
            } else {
                break;
            }
        }
        if self.eat(b'^') {
            let b = self.unary()?; // right to left, as usual: 2^3^2 = 2^9
            if let (Num::Int(x), Num::Int(y @ 0..=1000)) = (a, b) {
                if let Some(p) = x.checked_pow(y as u32) {
                    return Ok(Num::Int(p));
                }
            }
            return Ok(Num::Real(a.f().powf(b.f())));
        }
        Ok(a)
    }

    fn atom(&mut self) -> Result<Num, String> {
        let c = self.peek();
        if self.eat(b'(') {
            let v = self.sum()?;
            return if self.eat(b')') { Ok(v) } else { Err("a bracket isn't closed".into()) };
        }
        let from = self.at;
        let word = |p: &mut Self, ok: fn(&u8) -> bool| {
            while p.s.get(p.at).is_some_and(ok) {
                p.at += 1;
            }
        };
        if c.is_ascii_digit() || c == b'.' {
            word(self, |b| b.is_ascii_digit() || *b == b'.' || *b == b'_');
            // 1.5e-3 (but not the constant in 2e)
            let e = self.at;
            if self.s.get(e).is_some_and(|b| b | 32 == b'e') {
                let sign = self.s.get(e + 1).is_some_and(|b| matches!(b, b'+' | b'-')) as usize;
                if self.s.get(e + 1 + sign).is_some_and(u8::is_ascii_digit) {
                    self.at = e + 1 + sign;
                    word(self, u8::is_ascii_digit);
                }
            }
            let t = String::from_utf8_lossy(&self.s[from..self.at]).replace('_', "");
            return t.parse::<i128>().map(Num::Int).or_else(|_| t.parse::<f64>().map(Num::Real)).map_err(|_| format!("“{t}” isn't a number"));
        }
        if c.is_ascii_alphabetic() {
            word(self, |b| b.is_ascii_alphanumeric());
            let name = String::from_utf8_lossy(&self.s[from..self.at]).to_lowercase();
            if self.peek() != b'(' {
                return match name.as_str() {
                    "pi" => Ok(Num::Real(std::f64::consts::PI)),
                    "tau" => Ok(Num::Real(std::f64::consts::TAU)),
                    "e" => Ok(Num::Real(std::f64::consts::E)),
                    _ => Err(format!("it doesn't know “{name}”. Functions: {FUNCS}. Constants: pi, tau, e")),
                };
            }
            self.at += 1;
            let mut args = vec![self.sum()?];
            while self.eat(b',') {
                args.push(self.sum()?);
            }
            if !self.eat(b')') {
                return Err("a bracket isn't closed".into());
            }
            return call(&name, &args);
        }
        Err(if c == 0 { "it ends too early".into() } else { format!("it can't read “{}”", String::from_utf8_lossy(&self.s[self.at..]).chars().next().unwrap_or(' ')) })
    }
}

fn times(a: Num, b: Num) -> Num {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => x.checked_mul(y).map(Num::Int).unwrap_or(Num::Real(a.f() * b.f())),
        _ => Num::Real(a.f() * b.f()),
    }
}

fn gcd(a: i128, b: i128) -> i128 {
    if b == 0 { a.wrapping_abs() } else { gcd(b, a % b) }
}

fn call(name: &str, args: &[Num]) -> Result<Num, String> {
    let whole = |x: f64| if x.abs() < 1e30 { Num::Int(x as i128) } else { Num::Real(x) };
    let one = |f: fn(f64) -> f64| Ok(Num::Real(f(args[0].f())));
    match (name, args) {
        ("sqrt", [Num::Int(n)]) if *n >= 0 && ((*n as f64).sqrt().round() as i128).checked_mul((*n as f64).sqrt().round() as i128) == Some(*n) => Ok(Num::Int((*n as f64).sqrt().round() as i128)),
        ("sqrt", [_]) => one(f64::sqrt),
        ("cbrt", [_]) => one(f64::cbrt),
        ("abs", [Num::Int(n)]) => Ok(Num::Int(n.saturating_abs())),
        ("abs", [_]) => one(f64::abs),
        ("round", [x]) => Ok(whole(x.f().round())),
        ("round", [x, d]) => {
            let k = 10f64.powi(d.f().clamp(-15.0, 15.0) as i32);
            Ok(Num::Real((x.f() * k).round() / k))
        }
        ("floor", [x]) => Ok(whole(x.f().floor())),
        ("ceil", [x]) => Ok(whole(x.f().ceil())),
        ("exp", [_]) => one(f64::exp),
        ("ln", [_]) => one(f64::ln),
        ("log" | "log10", [_]) => one(f64::log10),
        ("log2", [_]) => one(f64::log2),
        ("log", [x, b]) => Ok(Num::Real(x.f().ln() / b.f().ln())),
        ("sin", [_]) => one(f64::sin),
        ("cos", [_]) => one(f64::cos),
        ("tan", [_]) => one(f64::tan),
        ("asin", [_]) => one(f64::asin),
        ("acos", [_]) => one(f64::acos),
        ("atan", [_]) => one(f64::atan),
        ("deg", [_]) => one(f64::to_degrees),
        ("rad", [_]) => one(f64::to_radians),
        ("min", v) => Ok(v.iter().copied().reduce(|a, b| if b.f() < a.f() { b } else { a }).unwrap()),
        ("max", v) => Ok(v.iter().copied().reduce(|a, b| if b.f() > a.f() { b } else { a }).unwrap()),
        ("mod", [_, b]) if b.f() == 0.0 => Err("it divides by zero".into()),
        ("mod", [Num::Int(a), Num::Int(b)]) => Ok(Num::Int(a.wrapping_rem_euclid(*b))),
        ("mod", [a, b]) => Ok(Num::Real(a.f().rem_euclid(b.f()))),
        ("gcd", [Num::Int(a), Num::Int(b)]) => Ok(Num::Int(gcd(*a, *b))),
        ("lcm", [Num::Int(a), Num::Int(b)]) if *a != 0 && *b != 0 => Ok((a / gcd(*a, *b)).checked_mul(*b).map(|x| Num::Int(x.wrapping_abs())).unwrap_or(Num::Real((a.max(b)).to_owned() as f64))),
        ("sqrt" | "cbrt" | "abs" | "round" | "floor" | "ceil" | "exp" | "ln" | "log" | "log10" | "log2" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "deg" | "rad" | "mod" | "gcd" | "lcm", _) => Err(format!("{name} got the wrong kind or number of values")),
        _ => Err(format!("it doesn't know “{name}”. Functions: {FUNCS}")),
    }
}

/// Work out an expression: "17% * 2,340.50" → "397.885".
pub fn calculate(text: &str) -> Result<String, String> {
    let mut t = text.trim().trim_end_matches('=').replace("**", "^").replace(['×', '·', '∙'], "*").replace(['÷', ':'], "/").replace(['−', '–'], "-").replace('π', "pi").replace('√', "sqrt").replace(['$', '€', '£', ' ', '\u{a0}', '\u{202f}'], " ");
    // "2,340.50": a comma with exactly three digits after it, outside a function's brackets, groups thousands
    if !t.contains(|c: char| c.is_ascii_alphabetic()) {
        let b = t.as_bytes();
        let group = |i: usize| b[i] == b',' && i > 0 && b[i - 1].is_ascii_digit() && b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count() == 3;
        let kept: Vec<u8> = (0..b.len()).filter(|&i| !group(i)).map(|i| b[i]).collect();
        t = String::from_utf8(kept).unwrap_or_default();
    }
    if t.trim().is_empty() {
        return Err("there was nothing to work out".into());
    }
    if t.len() > 2000 {
        return Err("it's too long".into());
    }
    let mut p = Parser { s: t.as_bytes(), at: 0, depth: 0 };
    let v = p.sum()?;
    if p.peek() != 0 {
        return Err(format!("it can't read “{}”", String::from_utf8_lossy(&p.s[p.at..])));
    }
    if !v.f().is_finite() {
        return Err("it has no finite result".into());
    }
    Ok(v.show())
}

// ---- the clock ------------------------------------------------------------------------------------------------

const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// Days since 1970-01-01 (Howard Hinnant's method), and back.
fn days_from(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn date_of(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, doy - (153 * mp + 2) / 5 + 1)
}

fn weekday(days: i64) -> &'static str {
    DAYS[(days + 3).rem_euclid(7) as usize]
}

/// "2026-12-24" as days, when it's a real date.
fn parse_date(t: &str) -> Option<i64> {
    let mut p = t.trim().get(..10)?.splitn(3, '-').map(|x| x.parse::<i64>().ok());
    let (y, m, d) = (p.next()??, p.next()??, p.next()??);
    let n = days_from(y, m, d);
    ((1..=12).contains(&m) && date_of(n) == (y, m, d)).then_some(n)
}

fn long(days: i64) -> String {
    let (y, m, d) = date_of(days);
    format!("{} {d} {} {y} ({y:04}-{m:02}-{d:02})", weekday(days), MONTHS[(m - 1) as usize])
}

/// What the clock says at `now` (unix seconds) for a zone `offset` minutes from UTC; `date`: also how far away
/// that day is.
pub fn clock_at(now: i64, offset: i64, date: &str) -> Result<String, String> {
    let local = now + offset * 60;
    let (days, secs) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let utc = now.rem_euclid(86_400);
    let sign = if offset < 0 { '-' } else { '+' };
    let mut out = format!("{}, {:02}:{:02} local time (UTC{sign}{:02}:{:02}; {:02}:{:02} UTC)", long(days), secs / 3600, secs / 60 % 60, offset.abs() / 60, offset.abs() % 60, utc / 3600, utc / 60 % 60);
    if !date.trim().is_empty() {
        let d = parse_date(date).ok_or_else(|| format!("“{date}” isn't a date like 2026-12-24"))?;
        let n = d - days;
        let far = match n {
            0 => "today".to_string(),
            1 => "tomorrow".to_string(),
            -1 => "yesterday".to_string(),
            _ => format!("{} days {}", n.abs(), if n > 0 { "from now" } else { "ago" }),
        };
        out.push_str(&format!("\n{} is {far}.", long(d)));
    }
    Ok(out)
}

#[cfg(unix)]
use crate::linux::utc_offset as offset;

/// This PC's time zone, in minutes from UTC.
#[cfg(windows)]
fn offset() -> i64 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut z: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    let kind = unsafe { GetTimeZoneInformation(&mut z) };
    // (1: winter time, 2: summer time)
    let bias = z.Bias + match kind { 1 => z.StandardBias, 2 => z.DaylightBias, _ => 0 };
    -bias as i64
}

pub fn clock(date: &str) -> Result<String, String> {
    clock_at(crate::session::now_secs() as i64, offset(), date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums() {
        for (q, a) in [
            ("2+3*4", "14"), ("(2+3)*4", "20"), ("2^3^2", "512"), ("-2^2", "-4"), ("2**10", "1024"), ("10/4", "2.5"), ("10/5", "2"),
            ("17% * 2,340.50", "397.885"), ("0.1+0.2", "0.3"), ("1/3", "0.333333333333"), ("sqrt(144)", "12"), ("√(2)", "1.41421356237"),
            ("20!", "2432902008176640000"), ("123456789012345678 * 9", "1111111101111111102"), ("2pi", "6.28318530718"), ("2(3+4)", "14"),
            ("max(3, 9, 4)", "9"), ("mod(17, 5)", "2"), ("log(8, 2)", "3"), ("round(2.345, 2)", "2.35"), ("1.5e3 + 1", "1501"), ("12 × 3 ÷ 9 =", "4"),
            ("$1,200 * 12", "14400"), ("2^200", "1.60693804426e60"), ("gcd(12, 18)", "6"), ("lcm(4, 6)", "12"), ("1,234,567 + 1", "1234568"),
        ] {
            assert_eq!(calculate(q).as_deref(), Ok(a), "{q}");
        }
        for bad in ["", "1/0", "2+", "(1", "foo(2)", "2 $ 3", "sqrt(-1)", "1 2", "rm -rf", "mod(1,0)", "9e999", "200!"] {
            assert!(calculate(bad).is_err(), "{bad}: {:?}", calculate(bad));
        }
        assert!(calculate(&"(".repeat(1500)).is_err() && calculate(&"-".repeat(1500)).is_err());
    }

    #[test]
    fn dates() {
        for d in [-800_000, -1, 0, 59, 11_016, 20_809, 900_000] {
            let (y, m, dd) = date_of(d);
            assert_eq!(days_from(y, m, dd), d);
        }
        assert_eq!(date_of(0), (1970, 1, 1));
        // 2026-12-22 15:04 UTC, two hours ahead
        let now = days_from(2026, 12, 22) * 86_400 + 15 * 3600 + 4 * 60;
        let t = clock_at(now, 120, "2027-01-01").unwrap();
        assert_eq!(t, "Tuesday 22 December 2026 (2026-12-22), 17:04 local time (UTC+02:00; 15:04 UTC)\nFriday 1 January 2027 (2027-01-01) is 10 days from now.");
        assert!(clock_at(now, -330, "").unwrap().contains("09:34 local time (UTC-05:30"));
        assert!(clock_at(now, 0, "2026-02-30").is_err() && clock_at(now, 0, "soon").is_err());
        assert!(clock("").is_ok());
    }
}
