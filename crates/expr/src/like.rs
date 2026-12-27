use std::fmt;

/// A compiled `LIKE` pattern. `%` matches any run of characters and `_` matches
/// exactly one. There is no escape character unless SQL asks for one, which is
/// not supported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LikePattern {
    text: String,
    kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Exact(String),
    Prefix(String),
    Suffix(String),
    Contains(String),
    General(Vec<char>),
}

impl LikePattern {
    pub fn new(text: &str) -> Self {
        let trimmed = text.trim_matches('%');
        let plain = !trimmed.contains(['%', '_']);
        let kind = match (plain, text.starts_with('%'), text.ends_with('%')) {
            (true, false, false) => Kind::Exact(trimmed.into()),
            (true, false, true) => Kind::Prefix(trimmed.into()),
            (true, true, false) => Kind::Suffix(trimmed.into()),
            (true, true, true) => Kind::Contains(trimmed.into()),
            _ => Kind::General(text.chars().collect()),
        };
        LikePattern {
            text: text.into(),
            kind,
        }
    }

    pub fn matches(&self, value: &str) -> bool {
        match &self.kind {
            Kind::Exact(p) => value == p,
            Kind::Prefix(p) => value.starts_with(p.as_str()),
            Kind::Suffix(p) => value.ends_with(p.as_str()),
            Kind::Contains(p) => value.contains(p.as_str()),
            Kind::General(p) => general(p, value),
        }
    }
}

/// Greedy matching that returns to the last `%` when a later character fails.
fn general(pattern: &[char], value: &str) -> bool {
    let value: Vec<char> = value.chars().collect();
    let (mut v, mut p) = (0, 0);
    let mut retry: Option<(usize, usize)> = None;
    while v < value.len() {
        match pattern.get(p) {
            Some('%') => {
                retry = Some((p + 1, v));
                p += 1;
            }
            Some(&c) if c == '_' || c == value[v] => {
                p += 1;
                v += 1;
            }
            _ => match retry {
                Some((after, from)) => {
                    retry = Some((after, from + 1));
                    p = after;
                    v = from + 1;
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '%')
}

impl fmt::Display for LikePattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::LikePattern;

    #[test]
    fn follows_sql_rules() {
        let cases = [
            ("abc", "abc", true),
            ("abc", "ABC", false),
            ("abc", "a%", true),
            ("abc", "%c", true),
            ("abc", "%b%", true),
            ("abc", "a_c", true),
            ("abc", "a_", false),
            ("", "%", true),
            ("", "", true),
            ("", "_", false),
            ("héllo", "h_llo", true),
            ("aXbXc", "a%b%c", true),
            ("mississippi", "m%iss%ip%i", true),
            ("mississippi", "m%iss%ix%", false),
            ("a%b", "a%b", true),
            ("a", "%%", true),
        ];
        for (value, pattern, expected) in cases {
            assert_eq!(
                LikePattern::new(pattern).matches(value),
                expected,
                "'{value}' LIKE '{pattern}'"
            );
        }
    }
}
