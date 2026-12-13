use sanitize_filename::{OptionsForCheck, is_sanitized_with_options};
/// 名称字符集：ASCII 字母、数字、下划线、连字符
pub fn is_name_char(value: char) -> bool {
    value.is_ascii_alphanumeric() || matches!(value, '_' | '-')
}

/// 至少一个名称字符，匹配 `^[a-zA-Z0-9_-]+$`
pub fn is_name(value: &str) -> bool {
    !value.is_empty() && value.chars().all(is_name_char)
}

/// 小写字母开头，匹配 `^[a-z][a-z0-9_-]*$`
pub fn is_lower_name(value: &str) -> bool {
    first_and_rest(value, |c| c.is_ascii_lowercase())
}

/// 字母或下划线开头，匹配 `^[a-zA-Z_][a-zA-Z0-9_-]*$`
pub fn is_symbol(value: &str) -> bool {
    first_and_rest(value, |c| c.is_ascii_alphabetic() || c == '_')
}

fn first_and_rest(value: &str, first: impl FnOnce(char) -> bool) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(first) && chars.all(is_name_char)
}

/// 单个跨平台路径组件，拒绝保留名称和控制字符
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
    use super::{is_lower_name, is_name, is_symbol};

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
}
