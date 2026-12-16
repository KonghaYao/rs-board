#[derive(Debug)]
pub struct Token<'a> {
    pub start: usize,
    pub end: usize,
    pub name: &'a str,
    pub exact: bool,
}

fn name_part(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"._-".contains(&b)
}

/// Offsets are byte positions at the boundaries of ASCII punctuation. Keeping
/// the offsets lets us rewrite a mention without reformatting the markdown.
pub fn tokens(text: &str) -> Vec<Token<'_>> {
    let b = text.as_bytes();
    let mut i = 0;
    let mut result = vec![];
    while i < b.len() {
        let start = i;
        let c = b[i];
        i += 1;
        if c == b'`' || (c == b'~' && b[start..].starts_with(b"~~~")) {
            while i < b.len() && b[i] == c {
                i += 1;
            }
            let marker = &text[start..i];
            if let Some(end) = text[i..].find(marker)
                && (marker.len() >= 3 || !text[i..i + end].contains('\n'))
            {
                i += end + marker.len();
            }
            continue;
        }
        if c != b'@' || (start > 0 && (name_part(b[start - 1]) || b[start - 1] == b'@')) {
            continue;
        }
        if b.get(i) == Some(&b'[') {
            i += 1;
            let left = i;
            while i < b.len() && b[i] != b']' && !b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i > left && b.get(i) == Some(&b']') {
                result.push(Token {
                    start,
                    end: i + 1,
                    name: &text[left..i],
                    exact: true,
                });
                i += 1;
            }
            continue;
        }
        if !b.get(i).is_some_and(u8::is_ascii_alphanumeric) {
            continue;
        }
        let left = i;
        while i < b.len() && (name_part(b[i]) || b[i] == b'/') {
            i += 1;
        }
        let mut end = i;
        while end > left && b[end - 1] == b'.' {
            end -= 1;
        }
        if b.get(end) == Some(&b':') && b.get(end + 1).is_some_and(|v| !v.is_ascii_whitespace()) {
            continue;
        }
        let name = &text[left..end];
        if name.split('/').all(|s| {
            s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && s.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        }) {
            result.push(Token {
                start,
                end,
                name,
                exact: false,
            });
        }
    }
    result
}
