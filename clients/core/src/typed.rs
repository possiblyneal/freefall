//! Typed text stays out of the run's printed log.
//!
//! The client prints its session log when a run ends (confirmations, brain
//! errors), and that output is often kept: a redirect, a terminal's
//! scrollback. A confirmation's summary is the line it asks about, so a
//! `type "..."` line would print the value the user said yes to. Here the
//! text of every type line becomes its length: `type [typed 7 chars]`.
//! The command itself still carries the text to the OS backend.

const QUOTES: [(char, char); 5] = [('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’'), ('`', '`')];

/// `s` with the text of each `type "..."`, `type #N "..."` and `write "..."`
/// replaced by its length, to the closing quote on that line or, without
/// one, to the end of the line.
pub fn without_typed_text(s: &str) -> String {
    s.split_inclusive('\n').map(|s| line(s, false)).collect()
}

/// A confirmation is raw command text. Never infer prose or an already
/// sanitized value from its spelling, even if it resembles our output.
pub fn confirmation_summary(s: &str) -> String {
    // A confirm.request carries one action. Literal line breaks can
    // belong to its typed value, including immediately after the verb.
    line(s, true)
}

fn line(s: &str, raw: bool) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some((verb_end, open)) = type_start(&chars, i, raw) {
            let body_end = chars.len() - usize::from(chars.last() == Some(&'\n'));
            let quoted = QUOTES.iter().any(|q| q.0 == chars[open] || q.1 == chars[open]);
            // Unquoted (`type hunter2`): the value is the rest of the line.
            let start = if quoted { open + 1 } else { open };
            let close = QUOTES.iter().find(|q| q.0 == chars[open]).map_or(chars[open], |q| q.1);
            let end = quoted
                .then(|| (start..body_end).rev().find(|&j| chars[j] == close))
                .flatten();
            let (value_end, tail) = match end {
                Some(e)
                    if e + 1 == body_end
                        || chars[e + 1..body_end].iter().collect::<String>() == " (password field)" =>
                {
                    (e, e + 1)
                }
                Some(_) => (body_end, body_end),
                None => (body_end, body_end),
            };
            // Count what the backend types, so an escaped newline and a
            // literal newline both count once. Still mask malformed input.
            let n = if raw {
                use crate::lines::{Line, parse};
                match parse(&chars[i..tail].iter().collect::<String>()) {
                    Ok(Line::Type { text } | Line::TypeElement { text, .. }) => text.chars().count(),
                    _ => value_end - start,
                }
            } else {
                value_end - start
            };
            out.extend(&chars[i..verb_end]);
            out.push_str(&format!(" [typed {n} char{}]", if n == 1 { "" } else { "s" }));
            out.extend(&chars[tail..]);
            return out;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Find the end of the verb and optional element id, then the value.
fn type_start(c: &[char], i: usize, raw: bool) -> Option<(usize, usize)> {
    if i > 0 && (c[i - 1].is_alphanumeric() || c[i - 1] == '_') {
        return None;
    }
    let word = ["type", "write"].into_iter().find(|w| {
        let n = w.len();
        i + n <= c.len() && c[i..i + n].iter().collect::<String>().eq_ignore_ascii_case(w)
    })?;
    let mut j = i + word.len();
    if j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
        return None;
    }
    let mut verb_end = j;
    // An element id: type #3 "..."
    let mut k = j;
    while k < c.len() && c[k].is_whitespace() {
        k += 1;
    }
    if k < c.len() && c[k] == '#' {
        let mut d = k + 1;
        while d < c.len() && c[d].is_whitespace() {
            d += 1;
        }
        let start = d;
        while d < c.len() && c[d].is_ascii_digit() {
            d += 1;
        }
        if d > start {
            verb_end = d;
            j = d;
        }
    }
    // A space or a colon, so a JSON key ("type": "x") is left alone.
    let mut k = j;
    let mut sep = false;
    while k < c.len() && c[k].is_whitespace() {
        k += 1;
        sep = true;
    }
    if k < c.len() && c[k] == ':' {
        k += 1;
        sep = true;
        while k < c.len() && c[k].is_whitespace() {
            k += 1;
        }
    }
    // At command boundaries the parser only requires a word boundary.
    // A JSON key inside prose still requires a separator after the verb.
    let command = at_command(c, i);
    if (!sep && !command) || k >= c.len() {
        return None;
    }
    if QUOTES.iter().any(|q| q.0 == c[k] || q.1 == c[k]) {
        return Some((verb_end, k));
    }
    if !command {
        return None;
    }
    if raw {
        return Some((verb_end, k));
    }
    // Brain errors may also contain prose or a previously redacted log.
    if c[i].is_ascii_uppercase() {
        return None;
    }
    let text = c[k..].iter().collect::<String>();
    let placeholder = text
        .trim_end()
        .strip_prefix("[typed ")
        .and_then(|s| s.strip_suffix(" chars]").or_else(|| s.strip_suffix(" char]")));
    (!placeholder.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))).then_some((verb_end, k))
}

/// The start of a line (after spaces and bullets) or right after ": ".
fn at_command(c: &[char], i: usize) -> bool {
    let mut j = i;
    while j > 0 && c[j - 1] != '\n' && (c[j - 1].is_whitespace() || matches!(c[j - 1], '-' | '*' | '>' | '`')) {
        j -= 1;
    }
    j == 0 || c[j - 1] == '\n' || (i >= 2 && c[i - 2] == ':' && c[i - 1] == ' ')
}

#[cfg(test)]
mod tests {
    use super::without_typed_text as w;

    #[test]
    fn type_lines_keep_only_their_length() {
        assert_eq!(
            w("confirm true: type \"hunter2\" (password field)"),
            "confirm true: type [typed 7 chars] (password field)"
        );
        assert_eq!(w("type #4 \"4111 1111 1111 1111\""), "type #4 [typed 19 chars]");
        assert_eq!(w("write: “ok”"), "write [typed 2 chars]");
        // Unquoted, as the parser takes it.
        assert_eq!(w("confirm true: type hunter2x"), "confirm true: type [typed 8 chars]");
        assert_eq!(w("type: hunter2x"), "type [typed 8 chars]");
        assert_eq!(w("type #3 hunter2x\nnext"), "type #3 [typed 8 chars]\nnext");
        assert_eq!(w("- type hunter2x"), "- type [typed 8 chars]");
        assert_eq!(
            w("brain error x: type 'unterminated"),
            "brain error x: type [typed 12 chars]"
        );
        assert_eq!(w("type \"a\"\npress return\n"), "type [typed 1 char]\npress return\n");
    }

    #[test]
    fn bracket_or_quote_in_payload_does_not_end_redaction() {
        for s in ["type [example-token]", "type [typed 1 char] token", "type \"x\" token"] {
            assert!(!w(s).contains("token"), "{s}");
        }
    }

    #[test]
    fn raw_commands_cannot_claim_their_value_was_sanitized() {
        for s in [
            "type [typed 041729 char]",
            "type [typed 41729 chars]",
            "type[example-token]",
            "type\"example-token\"",
            "tYpe example-token",
            "WRITE [example-token]",
            "write#2\"example-token\"",
        ] {
            assert!(crate::lines::parse(s).is_ok(), "{s}");
            let safe = super::confirmation_summary(s);
            assert!(!safe.contains("41729") && !safe.contains("token"), "{safe}");
        }
    }

    #[test]
    fn multiline_approval_is_one_command() {
        for s in [
            "type \"first\nexample-token\"",
            "type\nexample-token",
            "Pending action\ntype example-token",
            "write: \r\nexample-token",
            "type #2\n\"example-token\"",
            "type 'first\nexample-token' (password field)",
        ] {
            let safe = super::confirmation_summary(s);
            assert!(!safe.contains("token"), "{safe}");
        }
        assert_eq!(super::confirmation_summary(r#"type "a\nb""#), "type [typed 3 chars]");
        assert_eq!(super::confirmation_summary("type \"a\nb\""), "type [typed 3 chars]");
        assert_eq!(
            super::confirmation_summary("press return (send)"),
            "press return (send)"
        );
    }

    #[test]
    fn other_text_is_left_alone() {
        for s in [
            "press #2 (button \"Send\")",
            "{\"type\": \"object\"}",
            "prototype \"x\"",
            "typed \"x\"",
            "brain error x: the type of the field is unknown",
            "Type the query into the box",
            "type [typed 7 chars]",
            "",
        ] {
            assert_eq!(w(s), s);
        }
    }
}
