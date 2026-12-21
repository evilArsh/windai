use sanitize_filename::{OptionsForCheck, is_sanitized_with_options};

pub fn is_name_char(value: char) -> bool {
    value.is_ascii_alphanumeric() || matches!(value, '_' | '-')
}

pub fn is_name(value: &str) -> bool {
    !value.is_empty() && value.chars().all(is_name_char)
}

pub fn is_model_name(value: &str) -> bool {
    (1..=32).contains(&value.len()) && value.chars().all(|c| c == '.' || is_name_char(c))
}

pub fn is_lower_name(value: &str) -> bool {
    first_and_rest(value, |c| c.is_ascii_lowercase())
}

pub fn is_symbol(value: &str) -> bool {
    first_and_rest(value, |c| c.is_ascii_alphabetic() || c == '_')
}

fn first_and_rest(value: &str, first: impl FnOnce(char) -> bool) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(first) && chars.all(is_name_char)
}

pub fn is_file_component(value: &str) -> bool {
    !value.is_empty()
        && !value.chars().any(char::is_control)
        && !value
            .split_once('.')
            .is_some_and(|(stem, _)| stem.ends_with(' '))
        && is_sanitized_with_options(
            value,
            OptionsForCheck {
                windows: true,
                truncate: true,
            },
        )
}

#[cfg(test)]
mod tests {
    use super::{is_file_component, is_lower_name, is_model_name, is_name, is_symbol};

    #[test]
    fn model_names_allow_dots_and_at_most_32_ascii_characters() {
        assert!(is_model_name("model-1.0_x"));
        assert!(is_model_name(&"a".repeat(32)));
        for invalid in ["", "a/b", "中文", &"a".repeat(33)] {
            assert!(!is_model_name(invalid));
        }
    }

    #[test]
    fn a_name_holds_name_chars_and_at_least_one_of_them() {
        assert!(is_name("a"));
        assert!(is_name("Demo_1-x"));
        for value in ["", "a b", "a.b", "a!", "名前"] {
            assert!(!is_name(value), "{value} must not be a name");
        }
    }

    #[test]
    fn a_lower_name_starts_with_a_lowercase_letter() {
        assert!(is_lower_name("a_b-1"));
        for value in ["", "Demo", "1demo", "_demo", "-demo", "demo.x"] {
            assert!(!is_lower_name(value), "{value} must not be a lower name");
        }
    }

    #[test]
    fn a_symbol_starts_with_a_letter_or_an_underscore() {
        assert!(is_symbol("_x1"));
        assert!(is_symbol("Mcp-Fetch"));
        for value in ["", "1abc", "-abc", "a b", "a!"] {
            assert!(!is_symbol(value), "{value} must not be a symbol");
        }
    }

    #[test]
    fn a_file_component_cannot_escape_its_parent() {
        assert!(is_file_component("fetch"));
        for value in ["", ".", "..", "a/b", "a\\b"] {
            assert!(!is_file_component(value), "{value} must not be a component");
        }
    }
}
