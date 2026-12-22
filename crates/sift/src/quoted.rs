/// The value `text` starts with, in single or double quotes, and what follows
/// it.
pub fn quoted(text: &str) -> Option<(&str, &str)> {
    let quote = text.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    text[1..].split_once(quote)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_values() {
        assert_eq!(quoted(r#""it's" x"#), Some(("it's", " x")));
        assert_eq!(quoted(r#"'"'"#), Some(("\"", "")));
        assert_eq!(quoted("'open"), None);
        assert_eq!(quoted(" 'x'"), None);
        assert_eq!(quoted("æ"), None);
        assert_eq!(quoted(""), None);
    }
}
