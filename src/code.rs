//! Colours for code blocks: comments, strings, numbers and keywords, with one small reader for the languages models
//! write most. It never has to be exact: what it doesn't know stays plain.

use crate::markdown::escape;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Plain,
    Comment,
    Text,
    Number,
    Word,
    Name,
}

struct Lang {
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static str,
    /// triple quotes are strings over lines
    triple: bool,
    words: &'static str,
    any_case: bool,
}

const C_WORDS: &str = "if else for while do switch case default break continue return struct enum union class public private protected static const void int char float double long short unsigned signed bool true false null nullptr new delete this virtual override template typename namespace using include define try catch throw finally import package extends implements interface abstract final var let function async await yield of in typeof instanceof export from string number undefined readonly type get set func go defer chan map range select fallthrough val fun when object companion data sealed is as";

fn lang(name: &str) -> Option<Lang> {
    let l = |line, block, quotes, triple, words, any_case| Some(Lang { line, block, quotes, triple, words, any_case });
    let c = Some(("/*", "*/"));
    match name.to_ascii_lowercase().as_str() {
        "python" | "py" | "python3" => l(&["#"], None, "\"'", true, "and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield match case True False None self", false),
        "rust" | "rs" => l(&["//"], c, "\"", false, "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while u8 u16 u32 u64 usize i8 i16 i32 i64 isize f32 f64 bool str String Vec Option Result Some None Ok Err", false),
        "js" | "javascript" | "ts" | "typescript" | "jsx" | "tsx" | "java" | "c" | "cpp" | "c++" | "h" | "hpp" | "cs" | "csharp" | "c#" | "go" | "kotlin" | "kt" | "swift" | "php" | "dart" | "scala" => l(&["//"], c, "\"'`", false, C_WORDS, false),
        "json" | "jsonc" | "json5" => l(&["//"], None, "\"", false, "true false null", false),
        "bash" | "sh" | "shell" | "zsh" | "console" => l(&["#"], None, "\"'", false, "if then else elif fi for while do done case esac in function return export local echo cd exit set unset source sudo", false),
        "powershell" | "ps1" | "pwsh" => l(&["#"], Some(("<#", "#>")), "\"'", false, "if else elseif foreach for while do switch function param return try catch finally throw begin process end in true false null", true),
        "bat" | "cmd" => l(&["rem ", "REM ", "::"], None, "\"", false, "echo set if else for in do goto call exit not exist errorlevel pause off on", true),
        "sql" => l(&["--"], c, "'\"", false, "select from where and or not insert into values update set delete create table drop alter add join left right inner outer on group by order having limit offset as distinct union all null is in like between case when then else end primary key foreign references index view with count sum avg min max", true),
        "toml" | "ini" | "yaml" | "yml" | "conf" | "dockerfile" | "makefile" => l(&["#", ";"], None, "\"'", false, "true false null yes no on off from run cmd copy add workdir env expose entrypoint user arg", true),
        "css" | "scss" | "less" => l(&[], c, "\"'", false, "important media root hover focus none auto flex grid block inline solid", false),
        "html" | "xml" | "svg" | "vue" => l(&[], Some(("<!--", "-->")), "\"'", false, "", false),
        "lua" => l(&["--"], Some(("--[[", "]]")), "\"'", false, "and break do else elseif end false for function if in local nil not or repeat return then true until while", false),
        "ruby" | "rb" => l(&["#"], None, "\"'", false, "def end if else elsif unless while until for in do return class module begin rescue ensure yield self nil true false and or not require attr_accessor puts", false),
        "r" => l(&["#"], None, "\"'", false, "function if else for while repeat in next break return TRUE FALSE NULL NA library", false),
        _ => None,
    }
}

fn pieces<'a>(code: &'a str, l: &Lang, markup: bool) -> Vec<(Kind, &'a str)> {
    let mut out: Vec<(Kind, &str)> = Vec::new();
    let mut push = |k: Kind, s: &'a str| {
        if !s.is_empty() {
            out.push((k, s));
        }
    };
    let words: Vec<&str> = l.words.split(' ').filter(|w| !w.is_empty()).collect();
    let mut i = 0;
    let mut from = 0;
    while i < code.len() {
        let rest = &code[i..];
        let c = rest.chars().next().unwrap();
        // (kind, length) of what starts here
        let hit = if let Some((a, b)) = l.block.filter(|b| rest.starts_with(b.0)) {
            Some((Kind::Comment, rest[a.len()..].find(b).map(|n| a.len() + n + b.len()).unwrap_or(rest.len())))
        } else if l.line.iter().any(|m| rest.starts_with(m)) && !(c == '#' && code[..i].ends_with(['$', '{', '&'])) {
            Some((Kind::Comment, rest.find('\n').unwrap_or(rest.len())))
        } else if l.triple && (rest.starts_with("\"\"\"") || rest.starts_with("'''")) {
            Some((Kind::Text, rest[3..].find(&rest[..3]).map(|n| n + 6).unwrap_or(rest.len())))
        } else if l.quotes.contains(c) {
            let mut esc = false;
            let end = rest.char_indices().skip(1).find(|(_, x)| {
                if esc {
                    esc = false;
                    return false;
                }
                esc = *x == '\\';
                *x == c || (*x == '\n' && c != '`')
            });
            // (an apostrophe in text isn't a string's start)
            match end {
                Some((n, x)) if x == c => Some((Kind::Text, n + 1)),
                Some((n, _)) => Some((if markup { Kind::Plain } else { Kind::Text }, n)),
                None => Some((if markup { Kind::Plain } else { Kind::Text }, rest.len())),
            }
        } else if markup && c == '<' && rest[1..].starts_with(|x: char| x.is_ascii_alphabetic() || x == '/' || x == '!') {
            Some((Kind::Word, rest[1..].find(|x: char| !(x.is_ascii_alphanumeric() || "/!-:".contains(x))).map(|n| n + 1).unwrap_or(rest.len())))
        } else if c.is_ascii_digit() {
            Some((Kind::Number, rest.find(|x: char| !(x.is_ascii_alphanumeric() || x == '.' || x == '_')).unwrap_or(rest.len())))
        } else if c.is_alphabetic() || c == '_' {
            let n = rest.find(|x: char| !(x.is_alphanumeric() || x == '_')).unwrap_or(rest.len());
            let w = &rest[..n];
            let key = !markup && words.iter().any(|k| *k == w || (l.any_case && k.eq_ignore_ascii_case(w)));
            Some((if key { Kind::Word } else if !markup && rest[n..].starts_with('(') { Kind::Name } else { Kind::Plain }, n))
        } else {
            None
        };
        match hit {
            Some((Kind::Plain, n)) => i += n.max(c.len_utf8()),
            Some((k, n)) => {
                push(Kind::Plain, &code[from..i]);
                let n = n.max(c.len_utf8());
                push(k, &code[i..i + n]);
                i += n;
                from = i;
            }
            None => i += c.len_utf8(),
        }
    }
    push(Kind::Plain, &code[from..]);
    out
}

/// Text as the styled text takes it, keeping every space: the ones a paragraph would swallow become hard ones
/// (copying turns them back).
fn keep(t: &str, start: &mut bool) -> String {
    let mut out = String::with_capacity(t.len() * 2);
    for c in t.chars() {
        match c {
            '\n' => {
                if *start {
                    out.push('\u{a0}');
                }
                out.push('\n');
                *start = true;
            }
            ' ' if *start || out.ends_with(['\u{a0}', ' ']) => out.push('\u{a0}'),
            '\t' => out.push_str("\u{a0}\u{a0}\u{a0}\u{a0}"),
            '\r' => {}
            c => {
                *start = false;
                escape(&mut out, c);
            }
        }
    }
    out
}

/// The block for the window, coloured for a light or dark background. None: a language it doesn't know, or too long.
pub fn colored(code: &str, name: &str, dark: bool) -> Option<slint::StyledText> {
    if code.len() > 60_000 {
        return None;
    }
    let l = lang(name)?;
    let markup = matches!(name.to_ascii_lowercase().as_str(), "html" | "xml" | "svg" | "vue");
    let mut md = String::with_capacity(code.len() * 3);
    let mut start = true;
    for (k, t) in pieces(code, &l, markup) {
        let color = match (k, dark) {
            (Kind::Plain, _) => "",
            (Kind::Comment, true) => "#7f8a99",
            (Kind::Comment, false) => "#6b7685",
            (Kind::Text, true) => "#9ad28b",
            (Kind::Text, false) => "#2e7d32",
            (Kind::Number, true) => "#f0b072",
            (Kind::Number, false) => "#a8540a",
            (Kind::Word, true) => "#c3a6ff",
            (Kind::Word, false) => "#7a3fd0",
            (Kind::Name, true) => "#86b9ff",
            (Kind::Name, false) => "#1f5fc4",
        };
        // (a colour can't reach over a line's end)
        for (n, part) in t.split('\n').enumerate() {
            if n > 0 {
                md.push_str(&keep("\n", &mut start));
            }
            let p = keep(part, &mut start);
            if color.is_empty() || part.trim().is_empty() {
                md.push_str(&p);
            } else {
                md.push_str(&format!("<font color=\"{color}\">{p}</font>"));
            }
        }
    }
    slint::StyledText::from_markdown(&md).ok()
}

/// What a code block can be run as.
pub fn runs_as(lang: &str) -> &'static str {
    match lang.to_ascii_lowercase().as_str() {
        "python" | "py" | "python3" => "python",
        "bash" | "sh" | "shell" => "shell",
        "powershell" | "ps1" | "pwsh" => "powershell",
        "bat" | "cmd" => "cmd",
        "html" | "svg" => "html",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_never_change_the_text() {
        for (name, code) in [
            ("python", "def f(x):\n    # it's a note\n    return \"a # b\" + '''x\ny''' + str(1.5e3)\n\n\nprint(f(2))"),
            ("rust", "fn main() { let s = \"\\\"quoted\\\"\"; /* open"),
            ("html", "<!-- hi --><p class=\"a\">it's</p>\n<br/>"),
            ("bash", "echo ${#a} # count\n\tls 'x"),
            ("json", "{\"a\": [1, true, null]}"),
            ("python", "é = 'ü"),
        ] {
            let l = lang(name).unwrap();
            let all: String = pieces(code, &l, name == "html").iter().map(|p| p.1).collect();
            assert_eq!(all, code);
            assert!(colored(code, name, true).is_some() && colored(code, name, false).is_some(), "{name}");
        }
        let l = lang("python").unwrap();
        let p = pieces("x = 'a' # b", &l, false);
        assert!(p.iter().any(|(k, t)| *k == Kind::Text && *t == "'a'") && p.iter().any(|(k, t)| *k == Kind::Comment && *t == "# b"));
        assert!(colored("x", "klingon", true).is_none());
    }
}
