//! Tags are lower-case ASCII/Cyrillic tokens; parsing never panics.

pub(crate) const MAX_TAGS: usize = 16;
pub(crate) const MAX_TAG_LEN: usize = 24;

/// Splits free-form input into normalized, de-duplicated tags.
///
/// Tokens are separated by commas or any whitespace, trimmed, lower-cased,
/// truncated to `MAX_TAG_LEN` chars on a UTF-8 boundary, and capped at
/// `MAX_TAGS` entries. Tokens holding a control character are dropped whole.
pub(crate) fn parse_tags(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in input.split(|c: char| c == ',' || c.is_whitespace()) {
        let token = token.trim();
        if token.is_empty() || token.chars().any(char::is_control) {
            continue;
        }
        let tag: String = token.to_lowercase().chars().take(MAX_TAG_LEN).collect();
        if tag.is_empty() {
            continue;
        }
        if !out.contains(&tag) {
            out.push(tag);
            if out.len() == MAX_TAGS {
                break;
            }
        }
    }
    out
}

/// Case-insensitive substring test used by the tag filter.
pub(crate) fn tag_matches(tag: &str, query: &str) -> bool {
    if tag.is_empty() || query.is_empty() {
        return false;
    }
    tag.to_lowercase().contains(&query.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowercases_cyrillic_and_merges_duplicates() {
        assert_eq!(
            parse_tags("База, ОТЧЁТ\tотчёт"),
            vec!["база".to_string(), "отчёт".to_string()]
        );
    }

    #[test]
    fn caps_at_sixteen_tags() {
        let input: Vec<String> = (0..17).map(|i| format!("tag{i:02}")).collect();
        let tags = parse_tags(&input.join(","));
        assert_eq!(tags.len(), 16);
        assert_eq!(tags.first().map(String::as_str), Some("tag00"));
        assert_eq!(tags.last().map(String::as_str), Some("tag15"));
    }

    #[test]
    fn truncates_long_cyrillic_tag_on_char_boundary() {
        let tags = parse_tags(&"б".repeat(40));
        assert_eq!(tags[0], "б".repeat(24));
        assert_eq!(tags[0].chars().count(), 24);
        assert!(tags[0].is_char_boundary(tags[0].len()));
    }

    #[test]
    fn drops_duplicates_and_control_chars() {
        assert_eq!(parse_tags("база, База ,  база"), vec!["база".to_string()]);
        assert_eq!(parse_tags("ба\u{7}за, ок"), vec!["ок".to_string()]);
        assert!(parse_tags(" , ,\t ").is_empty());
    }

    #[test]
    fn matches_are_case_insensitive_substrings() {
        assert!(tag_matches("База", "баз"));
        assert!(!tag_matches("база", ""));
        assert!(!tag_matches("", "баз"));
        assert!(!tag_matches("база", "отчёт"));
    }
}
