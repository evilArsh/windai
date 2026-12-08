/// 名称字符集：ASCII 字母、数字、下划线、连字符
pub fn is_name_char(value: char) -> bool {
    value.is_ascii_alphanumeric() || matches!(value, '_' | '-')
}
