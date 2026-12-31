//! Formulas in replies. Models write them as LaTeX: `$x^2$` or `\(x^2\)` inside a line, `$$…$$` or `\[…\]` on their
//! own. In a line they're written with ordinary characters (x², √2, a/b), as the window's text can't hold pictures;
//! on their own they're laid out like a book would (RaTeX, with KaTeX's fonts built in) and shown as a picture. The
//! page for phones gets MathML, which browsers draw themselves.

use std::cell::RefCell;
use std::collections::HashMap;

/// Marks around letters that are variables (set in italics); never part of a reply's own text.
pub const VAR: (char, char) = ('\u{e000}', '\u{e001}');

/// `\( \)` and `\[ \]` as `$` and `$$` (the only marks the markdown parser knows), leaving code alone.
pub fn dollars(src: &str) -> std::borrow::Cow<'_, str> {
    if !src.contains("\\(") && !src.contains("\\[") {
        return src.into();
    }
    let mut out = String::with_capacity(src.len());
    let mut fence: Option<(char, usize)> = None;
    let mut display: Option<String> = None;
    for line in src.split_inclusive('\n') {
        let t = line.trim_start();
        let mark = t.chars().next().filter(|c| *c == '`' || *c == '~');
        let run = mark.map(|c| t.chars().take_while(|x| *x == c).count()).unwrap_or(0);
        if display.is_none() && run >= 3 {
            match fence {
                Some((c, n)) if Some(c) == mark && run >= n => fence = None,
                None => fence = Some((mark.unwrap(), run)),
                _ => {}
            }
            out.push_str(line);
            continue;
        }
        if fence.is_some() {
            out.push_str(line);
            continue;
        }
        let mut rest = line;
        let mut code = false;
        while !rest.is_empty() {
            if let Some(d) = display.as_mut() {
                match rest.find("\\]") {
                    Some(i) => {
                        d.push_str(&rest[..i]);
                        rest = &rest[i + 2..];
                        // (an empty line would end the paragraph, and the formula with it)
                        let inner: Vec<&str> = d.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                        out.push_str("$$");
                        out.push_str(&inner.join(" "));
                        out.push_str("$$");
                        display = None;
                    }
                    None => {
                        d.push_str(rest);
                        rest = "";
                    }
                }
                continue;
            }
            let c = rest.chars().next().unwrap();
            if c == '`' {
                code = !code;
            } else if c == '\\' && !code {
                if rest.starts_with("\\\\") {
                    out.push_str("\\\\");
                    rest = &rest[2..];
                    continue;
                }
                if let Some(r) = rest.strip_prefix("\\(") {
                    if let Some(i) = r.find("\\)") {
                        out.push('$');
                        out.push_str(r[..i].trim());
                        out.push('$');
                        rest = &r[i + 2..];
                        continue;
                    }
                }
                if let Some(r) = rest.strip_prefix("\\[") {
                    display = Some(String::new());
                    rest = r;
                    continue;
                }
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    // not closed (yet): as it was written
    if let Some(d) = display {
        out.push_str("\\\\[");
        out.push_str(&d);
    }
    out.into()
}

/// Just a number ("$1000$", "$1$"): models put those in dollars too.
fn symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "alpha" => "α", "beta" => "β", "gamma" => "γ", "delta" => "δ", "epsilon" | "varepsilon" => "ε", "zeta" => "ζ", "eta" => "η", "theta" | "vartheta" => "θ",
        "iota" => "ι", "kappa" => "κ", "lambda" => "λ", "mu" => "μ", "nu" => "ν", "xi" => "ξ", "pi" => "π", "rho" => "ρ", "sigma" => "σ", "tau" => "τ",
        "upsilon" => "υ", "phi" | "varphi" => "φ", "chi" => "χ", "psi" => "ψ", "omega" => "ω", "Gamma" => "Γ", "Delta" => "Δ", "Theta" => "Θ", "Lambda" => "Λ",
        "Xi" => "Ξ", "Pi" => "Π", "Sigma" => "Σ", "Phi" => "Φ", "Psi" => "Ψ", "Omega" => "Ω",
        "times" => " × ", "cdot" => "·", "div" => " ÷ ", "pm" => " ± ", "mp" => " ∓ ", "le" | "leq" => " ≤ ", "ge" | "geq" => " ≥ ", "ne" | "neq" => " ≠ ",
        "approx" => " ≈ ", "equiv" => " ≡ ", "sim" => " ∼ ", "cong" => " ≅ ", "propto" => " ∝ ", "ll" => " ≪ ", "gg" => " ≫ ", "in" => " ∈ ", "notin" => " ∉ ",
        "subset" => " ⊂ ", "subseteq" => " ⊆ ", "supset" => " ⊃ ", "cup" => " ∪ ", "cap" => " ∩ ", "setminus" => " \\ ", "emptyset" | "varnothing" => "∅",
        "forall" => "∀", "exists" => "∃", "neg" | "lnot" => "¬", "land" | "wedge" => " ∧ ", "lor" | "vee" => " ∨ ", "oplus" => " ⊕ ", "otimes" => " ⊗ ",
        "to" | "rightarrow" | "longrightarrow" => " → ", "leftarrow" | "gets" => " ← ", "Rightarrow" | "implies" | "Longrightarrow" => " ⇒ ", "iff" | "Leftrightarrow" => " ⇔ ",
        "leftrightarrow" => " ↔ ", "mapsto" => " ↦ ", "infty" => "∞", "partial" => "∂", "nabla" => "∇", "sum" => "∑", "prod" => "∏", "int" => "∫", "oint" => "∮",
        "ldots" | "dots" => "…", "cdots" => "⋯", "circ" => "∘", "degree" => "°", "prime" => "′", "angle" => "∠", "perp" => " ⊥ ", "parallel" => " ∥ ", "mid" => " ∣ ",
        "hbar" => "ħ", "ell" => "ℓ", "Re" => "ℜ", "Im" => "ℑ", "aleph" => "ℵ", "star" => "⋆", "ast" => "∗", "bullet" => "•", "therefore" => "∴", "because" => "∵",
        "langle" => "⟨", "rangle" => "⟩", "lfloor" => "⌊", "rfloor" => "⌋", "lceil" => "⌈", "rceil" => "⌉", "lbrace" => "{", "rbrace" => "}", "vert" | "lvert" | "rvert" => "|",
        "Vert" | "lVert" | "rVert" | "|" => "‖", "quad" => "  ", "qquad" => "    ", "backslash" => "\\",
        "sin" => "sin", "cos" => "cos", "tan" => "tan", "cot" => "cot", "sec" => "sec", "csc" => "csc", "arcsin" => "arcsin", "arccos" => "arccos", "arctan" => "arctan",
        "sinh" => "sinh", "cosh" => "cosh", "tanh" => "tanh", "log" => "log", "ln" => "ln", "exp" => "exp", "lim" => "lim", "max" => "max", "min" => "min", "sup" => "sup",
        "inf" => "inf", "det" => "det", "dim" => "dim", "ker" => "ker", "gcd" => "gcd", "arg" => "arg", "deg" => "deg", "Pr" => "Pr", "bmod" | "mod" => " mod ",
        _ => return None,
    })
}

/// `t` in small raised or lowered characters, when each of them exists.
fn small(t: &str, up: bool) -> Option<String> {
    const FROM: &str = "0123456789+-−=()abcdefghijklmnoprstuvwxyzβγδφχ";
    const UP: &str = "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁻⁼⁽⁾ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖʳˢᵗᵘᵛʷˣʸᶻᵝᵞᵟᵠᵡ";
    // ('·': there's none)
    const DOWN: &str = "₀₁₂₃₄₅₆₇₈₉₊₋₋₌₍₎ₐ···ₑ··ₕᵢⱼₖₗₘₙₒₚᵣₛₜᵤᵥ·ₓ··ᵦᵧ·ᵩᵪ";
    let to = if up { UP } else { DOWN };
    t.chars()
        .filter(|c| *c != VAR.0 && *c != VAR.1 && *c != ' ')
        .map(|c| if up && c == '′' { Some('′') } else { FROM.chars().position(|f| f == c).and_then(|i| to.chars().nth(i)).filter(|x| *x != '·') })
        .collect()
}

fn bare_len(t: &str) -> usize {
    t.chars().filter(|c| *c != VAR.0 && *c != VAR.1).count()
}

/// Put brackets around what isn't one thing (`a+b`, not `ab`).
fn grouped(t: &str) -> String {
    let t = t.trim();
    let one = !t.chars().any(|c| " +-−=/·×±".contains(c)) || (t.starts_with('(') && t.ends_with(')') && !t[1..t.len() - 1].contains(['(', ')']));
    if one { t.to_string() } else { format!("({t})") }
}

struct Reader<'a> {
    s: std::iter::Peekable<std::str::Chars<'a>>,
    /// something a line of text can't show
    hard: bool,
    depth: u32,
}

impl Reader<'_> {
    fn name(&mut self) -> String {
        let mut n = String::new();
        while let Some(c) = self.s.peek().copied().filter(char::is_ascii_alphabetic) {
            n.push(c);
            self.s.next();
        }
        if n.is_empty() {
            n.extend(self.s.next());
        }
        n
    }

    /// What a command or `^` applies to: a group, a command, or one character.
    fn arg(&mut self) -> String {
        while self.s.peek() == Some(&' ') {
            self.s.next();
        }
        match self.s.peek().copied() {
            Some('{') => {
                self.s.next();
                self.until(Some('}'))
            }
            Some(_) => self.one(),
            None => String::new(),
        }
    }

    /// A group's text as it stands (`\text{…}`).
    fn raw(&mut self) -> String {
        while self.s.peek() == Some(&' ') {
            self.s.next();
        }
        if self.s.peek() != Some(&'{') {
            return self.s.next().map(String::from).unwrap_or_default();
        }
        self.s.next();
        let (mut out, mut open) = (String::new(), 1);
        for c in self.s.by_ref() {
            match c {
                '{' => open += 1,
                '}' => open -= 1,
                '\\' => continue,
                _ => {}
            }
            if open == 0 {
                break;
            }
            if c != '{' && c != '}' {
                out.push(c);
            }
        }
        out
    }

    fn until(&mut self, end: Option<char>) -> String {
        self.depth += 1;
        if self.depth > 40 {
            self.hard = true;
            return String::new();
        }
        let mut out = String::new();
        while let Some(c) = self.s.peek().copied() {
            if Some(c) == end {
                self.s.next();
                break;
            }
            let t = self.one();
            // (one space at most where two meet, and none beside a bracket)
            if t.starts_with(' ') && (out.is_empty() || out.ends_with(' ') || out.ends_with('(')) { out.push_str(t.trim_start()) } else { out.push_str(&t) }
        }
        self.depth -= 1;
        out
    }

    fn one(&mut self) -> String {
        let Some(c) = self.s.next() else { return String::new() };
        match c {
            '\\' => self.command(),
            '{' => self.until(Some('}')),
            '^' | '_' => {
                let a = self.arg();
                if a.trim().is_empty() {
                    return String::new();
                }
                small(&a, c == '^').unwrap_or_else(|| {
                    if a == "∘" { "°".into() } else if bare_len(&a) == 1 { format!("{c}{a}") } else { format!("{c}({})", a.trim()) }
                })
            }
            '\'' => "′".into(),
            '~' => " ".into(),
            '&' => {
                self.hard = true;
                " ".into()
            }
            ' ' | '\n' => String::new(),
            '-' => if true { "−".into() } else { String::new() },
            '=' | '<' | '>' => format!(" {c} "),
            '+' => " + ".into(),
            ',' => ", ".into(),
            c if c.is_alphabetic() => format!("{}{c}{}", VAR.0, VAR.1),
            c => c.to_string(),
        }
    }

    fn command(&mut self) -> String {
        let n = self.name();
        match n.as_str() {
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let (a, b) = (self.arg(), self.arg());
                if a.contains('/') || b.contains('/') {
                    self.hard = true;
                }
                format!("{}/{}", grouped(&a), grouped(&b))
            }
            "binom" => format!("C({}, {})", self.arg(), self.arg()),
            "sqrt" => {
                let mut root = "√".to_string();
                if self.s.peek() == Some(&'[') {
                    self.s.next();
                    let i = self.until(Some(']'));
                    root = match i.trim() { "3" => "∛".into(), "4" => "∜".into(), i => format!("{}√", small(i, true).unwrap_or_else(|| i.to_string())) };
                }
                let a = self.arg();
                if bare_len(a.trim()) == 1 || a.trim().chars().all(|c| c.is_ascii_digit()) { format!("{root}{}", a.trim()) } else { format!("{root}({})", a.trim()) }
            }
            "text" | "textbf" | "textit" | "mathrm" | "operatorname" | "textrm" | "mbox" | "texttt" | "mathtt" | "mathsf" | "mathit" => self.raw(),
            "mathbf" | "boldsymbol" | "bm" | "mathcal" | "mathfrak" | "displaystyle" | "textstyle" | "limits" | "nolimits" => if n.starts_with("display") || n.starts_with("textst") || n.ends_with("limits") { String::new() } else { self.arg() },
            "mathbb" => {
                let a = self.raw();
                a.chars().map(|c| match c { 'R' => 'ℝ', 'N' => 'ℕ', 'Z' => 'ℤ', 'Q' => 'ℚ', 'C' => 'ℂ', 'P' => 'ℙ', 'E' => '𝔼', c => c }).collect()
            }
            "boxed" | "fbox" => self.arg(),
            "hat" | "bar" | "overline" | "vec" | "tilde" | "dot" | "ddot" | "widehat" | "widetilde" => {
                let a = self.arg();
                if bare_len(&a) != 1 {
                    self.hard = true;
                }
                let mark = match n.as_str() { "hat" | "widehat" => '\u{302}', "vec" => '\u{20d7}', "tilde" | "widetilde" => '\u{303}', "dot" => '\u{307}', "ddot" => '\u{308}', _ => '\u{304}' };
                let mut a = a;
                let at = a.find(VAR.1).unwrap_or(a.len());
                a.insert(at, mark);
                a
            }
            "left" | "right" | "big" | "Big" | "bigl" | "bigr" | "Bigl" | "Bigr" | "bigg" | "Bigg" | "biggl" | "biggr" => match self.s.peek() {
                Some('.') => {
                    self.s.next();
                    String::new()
                }
                _ => String::new(),
            },
            "pmod" => format!(" (mod {})", self.arg()),
            "begin" | "end" | "overset" | "underset" | "stackrel" | "overbrace" | "underbrace" | "substack" => {
                self.hard = true;
                String::new()
            }
            "," | ";" | ":" | " " | "enspace" | "thinspace" => " ".into(),
            "!" => String::new(),
            "\\" | "newline" => {
                self.hard = true;
                " ".into()
            }
            "%" | "$" | "#" | "&" | "_" | "{" | "}" => n,
            _ => match symbol(&n) {
                Some("sin" | "cos" | "tan" | "cot" | "sec" | "csc" | "sinh" | "cosh" | "tanh" | "arcsin" | "arccos" | "arctan" | "log" | "ln" | "exp" | "lim" | "max" | "min" | "sup" | "inf" | "det" | "gcd" | "dim" | "ker" | "arg" | "deg") => {
                    let after = self.s.peek().is_some_and(|c| *c == ' ' || c.is_alphanumeric() || *c == '\\');
                    if after { format!("{NAME}{n} ") } else { format!("{NAME}{n}") }
                }
                Some(s) => s.to_string(),
                None => {
                    self.hard = true;
                    n
                }
            },
        }
    }
}

/// Stands before a function's name until the line is done.
const NAME: char = '\u{e002}';

/// A formula in ordinary characters, letters between [`VAR`] marks being variables; and whether that does it justice.
pub fn line(tex: &str) -> (String, bool) {
    let mut r = Reader { s: tex.trim().chars().peekable(), hard: false, depth: 0 };
    let t = r.until(None);
    // letters next to each other are one run
    let t = t.replace(&format!("{}{}", VAR.1, VAR.0), "");
    // a function's name stands apart from what's before it: "n log n"
    let mut out = String::with_capacity(t.len());
    for c in t.chars() {
        if c != NAME {
            out.push(c);
        } else if out.ends_with(|p: char| p.is_alphanumeric() || p == VAR.1 || p == ')') {
            out.push(' ');
        }
    }
    let t = out;
    (t.trim().to_string(), !r.hard)
}

/// Is it laid out better than a line can?
pub fn tall(tex: &str) -> bool {
    ["\\frac", "\\dfrac", "\\sum", "\\int", "\\prod", "\\lim", "\\begin", "\\sqrt", "\\binom", "\\over", "\\under"].iter().any(|c| tex.contains(c))
}

/// A drawn formula: black on nothing (the window colours it), and its size.
#[derive(Clone, Default)]
pub struct Drawn {
    pub image: slint::Image,
    pub width: f32,
    pub height: f32,
}

thread_local! {
    static DRAWN: RefCell<HashMap<(String, u32), Option<Drawn>>> = RefCell::default();
}

/// Lay a formula out. `scale`: the window's, so it's sharp. None when it isn't valid (or not finished yet).
pub fn draw(tex: &str, scale: f32) -> Option<Drawn> {
    if tex.len() > 6000 {
        return None;
    }
    let key = (tex.to_string(), (scale * 100.0) as u32);
    if let Some(d) = DRAWN.with_borrow(|m| m.get(&key).cloned()) {
        return d;
    }
    // (someone else's code on text from a model: a panic there must not end the app)
    let d = crate::guarded(|| render(tex, scale)).flatten();
    DRAWN.with_borrow_mut(|m| {
        if m.len() > 300 {
            m.clear();
        }
        m.insert(key, d.clone());
    });
    d
}

/// Forget the drawn formulas (a chat was cleared or locked).
pub fn forget() {
    DRAWN.with_borrow_mut(HashMap::clear);
}

const EM: f32 = 17.0;

fn render(tex: &str, scale: f32) -> Option<Drawn> {
    let nested = tex.chars().fold((0i32, 0i32), |(n, max), c| match c { '{' => (n + 1, max.max(n + 1)), '}' => (n - 1, max), _ => (n, max) }).1;
    if nested > 40 {
        return None;
    }
    let nodes = ratex_parser::parse(tex).ok()?;
    let list = ratex_layout::to_display_list(&ratex_layout::layout(&nodes, &ratex_layout::LayoutOptions::default()));
    if list.width <= 0.0 || list.width > 400.0 {
        return None;
    }
    let opt = ratex_render::RenderOptions { font_size: EM, padding: 2.0, background_color: ratex_types::color::Color::new(0.0, 0.0, 0.0, 0.0), device_pixel_ratio: scale.clamp(1.0, 4.0), ..Default::default() };
    let png = ratex_render::render_to_png(&list, &opt).ok()?;
    let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    let s = opt.device_pixel_ratio;
    Some(Drawn { image: slint::Image::from_rgba8(buf), width: w as f32 / s, height: h as f32 / s })
}

/// Only MathML's own tags and harmless attributes stay tags; anything else in `m` becomes text. (The library
/// doesn't escape everything a formula can hold, and this goes into the page as HTML.)
fn only_math(m: &str) -> String {
    const TAGS: [&str; 26] = ["math", "mrow", "mi", "mo", "mn", "mtext", "ms", "mspace", "mfrac", "msqrt", "mroot", "msub", "msup", "msubsup", "munder", "mover", "munderover", "mmultiscripts", "mprescripts", "none", "mtable", "mtr", "mtd", "mstyle", "mpadded", "mphantom"];
    const ATTRS: [&str; 20] = ["display", "mathvariant", "stretchy", "symmetric", "fence", "separator", "form", "largeop", "movablelimits", "accent", "accentunder", "displaystyle", "scriptlevel", "width", "height", "depth", "lspace", "rspace", "minsize", "maxsize"];
    let tag = |t: &str| -> Option<(String, usize)> {
        let end = t.find('>')?;
        let inner = &t[1..end];
        let (close, inner) = inner.strip_prefix('/').map(|r| (true, r)).unwrap_or((false, inner));
        let (empty, inner) = inner.strip_suffix('/').map(|r| (true, r)).unwrap_or((false, inner));
        let name = inner.split_whitespace().next()?;
        if !TAGS.contains(&name) || inner.contains('<') || !inner.starts_with(name) {
            return None;
        }
        let mut out = format!("<{}{name}", if close { "/" } else { "" });
        let mut rest = inner[name.len()..].trim_start();
        while let Some((key, after)) = rest.split_once("=\"").filter(|_| !close) {
            let (value, after) = after.split_once('"')?;
            let plain = value.chars().all(|c| c.is_ascii_alphanumeric() || " .-+%#".contains(c));
            if ATTRS.contains(&key) && plain {
                out.push_str(&format!(" {key}=\"{value}\""));
            }
            rest = after.trim_start();
        }
        out.push_str(if empty { "/>" } else { ">" });
        Some((out, end + 1))
    };
    let mut out = String::with_capacity(m.len());
    let mut i = 0;
    while let Some(c) = m[i..].chars().next() {
        match c {
            '<' => match tag(&m[i..]) {
                Some((t, n)) => {
                    out.push_str(&t);
                    i += n;
                    continue;
                }
                None => out.push_str("&lt;"),
            },
            '>' => out.push_str("&gt;"),
            '&' if ["&lt;", "&gt;", "&amp;", "&quot;", "&nbsp;"].iter().any(|e| m[i..].starts_with(e)) => out.push('&'),
            '&' => out.push_str("&amp;"),
            c => out.push(c),
        }
        i += c.len_utf8();
    }
    out
}

/// MathML for the page (a formula that isn't valid is shown as written).
pub fn mathml(tex: &str, display: bool) -> String {
    let escaped = tex.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let raw = || format!("<code>{escaped}</code>");
    if tex.len() > 6000 || tex.contains("\\href") || tex.contains("\\url") {
        return raw();
    }
    crate::guarded(|| page(tex, display)).flatten().unwrap_or_else(raw)
}

fn page(tex: &str, display: bool) -> Option<String> {
    let store = pulldown_latex::Storage::new();
    let events: Vec<_> = pulldown_latex::Parser::new(tex, &store).collect();
    if events.iter().any(|e| e.is_err()) {
        return None;
    }
    let mut out = String::new();
    let cfg = pulldown_latex::RenderConfig { display_mode: if display { pulldown_latex::config::DisplayMode::Block } else { pulldown_latex::config::DisplayMode::Inline }, ..Default::default() };
    pulldown_latex::push_mathml(&mut out, events.into_iter(), cfg).ok()?;
    Some(only_math(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(t: &str) -> String {
        line(t).0.replace([VAR.0, VAR.1], "")
    }

    #[test]
    fn formulas_in_a_line() {
        assert_eq!(l("1000239839392"), "1000239839392");
        assert_eq!(l("N-1"), "N−1");
        assert_eq!(l("x^2 + y_1 \\le 3"), "x² + y₁ ≤ 3");
        assert_eq!(l("\\frac{a+b}{2}"), "(a + b)/2");
        assert_eq!(l("\\sqrt{2} \\approx 1.41"), "√2 ≈ 1.41");
        assert_eq!(l("e^{i\\pi} = -1"), "e^(iπ) = −1");
        assert_eq!(l("x \\in \\mathbb{R}, \\; t_{\\text{max}} = 90^\\circ"), "x ∈ ℝ, tₘₐₓ = 90°");
        assert_eq!(l("O(n \\log n)"), "O(n log n)");
        assert!(!line("\\begin{matrix}a\\end{matrix}").1 && line("a_1").1);
        // unfinished, or nonsense: no loop, no panic (a debug build needs more room for these than a test's thread has)
        let odd = || {
            for t in ["\\frac{1", "^", "\\", "{{{{", "}}", "\\sqrt[", "\\text{a", "_{", "\\left", &"{".repeat(500), &"\\frac".repeat(300)] {
                let _ = line(t);
                let _ = render(t, 1.0);
                let _ = mathml(t, true);
            }
        };
        std::thread::Builder::new().stack_size(16 << 20).spawn(odd).unwrap().join().unwrap();
    }

    #[test]
    fn brackets_become_dollars_outside_code() {
        assert_eq!(dollars("a \\(x\\) b"), "a $x$ b");
        assert_eq!(dollars("\\[\n x \n\n = 1\n\\]\n"), "$$x = 1$$\n");
        for same in ["`\\(x\\)`", "```\n\\(x\\)\n```\n", "a \\\\(x", "plain (x) [y]"] {
            assert_eq!(dollars(same), same);
        }
        assert_eq!(dollars("see \\[ x"), "see \\\\[ x");
    }

    #[test]
    fn drawn_and_for_the_page() {
        let d = render("\\int_0^1 x^2\\,dx = \\frac{1}{3}", 2.0).unwrap();
        assert!(d.width > 60.0 && d.height > 20.0 && d.image.size().width as f32 >= d.width * 1.9);
        assert!(render("\\frac{1}{", 1.0).is_none());
        let m = mathml("a < b", true);
        assert!(m.starts_with("<math") && m.contains("&lt;"), "{m}");
        assert!(mathml("\\frac{1}{2}", true).contains("<mfrac"));
        // nothing but formulas gets into the page
        for bad in ["\\text{<script>x</script>}", "\\operatorname{<img src=x onerror=y>}", "\\mathrm{<b>}", "<img src=x>", "\\color{red\" onload=\"x}{y}", "\\text{<mi onclick=\"x()\">}"] {
            let m = mathml(bad, false).to_lowercase();
            // (the same words as text are fine: only what stands inside a tag counts)
            let tags: Vec<&str> = m.split('<').skip(1).map(|t| t.split('>').next().unwrap()).collect();
            assert!(!tags.iter().any(|t| ["script", "img", "b", "onclick", "onload"].iter().any(|w| *t == *w || t.starts_with(&format!("{w} ")) || t.contains(&format!("{w}=")))), "{bad}: {m}");
        }
        assert_eq!(only_math("<mi style=\"x\" width=\"1em\" onclick=\"a()\">&copy; a>b</mi><a href=\"x\">"), "<mi width=\"1em\">&amp;copy; a&gt;b</mi>&lt;a href=\"x\"&gt;");
        assert_eq!(mathml("\\frac{<b>", false), "<code>\\frac{&lt;b&gt;</code>");
        assert!(mathml("\\href{javascript:alert(1)}{x}", false).starts_with("<code>"));
    }
}
