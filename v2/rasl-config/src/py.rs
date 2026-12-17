//! Python's `repr` of strings and lists of strings, for error messages whose text must match
//! Python's (`Available: ['a', 'b']`, `got '7x'`).

/// Python's `repr(text)` for a str.
pub(crate) fn repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if !is_printable(c) => {
                let n = c as u32;
                if n < 0x100 {
                    out.push_str(&format!("\\x{n:02x}"));
                } else if n < 0x10000 {
                    out.push_str(&format!("\\u{n:04x}"));
                } else {
                    out.push_str(&format!("\\U{n:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `str.isprintable` for one character, as far as Rust's standard library can tell:
/// control characters (Cc), separators other than the space (Zs, Zl, Zp), the format
/// characters (Cf) and private-use characters (Co) are not printable. Unassigned code points
/// (Cn), which Python also escapes, are printed as they are.
fn is_printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    !matches!(c as u32,
            0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2
            | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F
            | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F
            | 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD
    )
}

/// Python's `repr(list_of_str)`: `['a', 'b']`.
pub(crate) fn repr_list<S: AsRef<str>>(items: impl IntoIterator<Item = S>) -> String {
    let inner: Vec<String> = items.into_iter().map(|s| repr(s.as_ref())).collect();
    format!("[{}]", inner.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_matches_python() {
        assert_eq!(repr("abc"), "'abc'");
        assert_eq!(repr("it's"), "\"it's\"");
        assert_eq!(repr("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(repr("a\nb"), "'a\\nb'");
        assert_eq!(repr_list(["a", "b"]), "['a', 'b']");
        assert_eq!(repr_list(Vec::<String>::new()), "[]");
        // Non-printables, as Python 3.13 prints them
        assert_eq!(repr("a\u{a0}b"), "'a\\xa0b'");
        assert_eq!(repr("\u{85}"), "'\\x85'");
        assert_eq!(repr("\u{200b}"), "'\\u200b'");
        assert_eq!(repr("é"), "'é'");
        assert_eq!(repr("\u{3000}"), "'\\u3000'");
        assert_eq!(repr("\u{e000}"), "'\\ue000'");
        assert_eq!(repr("\u{10fffd}"), "'\\U0010fffd'");
    }
}
