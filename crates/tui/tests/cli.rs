use std::process::Command;

fn output(flag: &str) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_windai"))
        .arg(flag)
        .env("WIND_TUI_CACHE_SIZE", "invalid")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn version_works_without_a_terminal_or_valid_cache_size() {
    for flag in ["--version", "-V"] {
        assert_eq!(
            output(flag),
            concat!("windai ", env!("CARGO_PKG_VERSION"), "\n")
        );
    }
}

#[test]
fn help_lists_version_and_cache_options() {
    let help = output("--help");
    assert_eq!(output("-h"), help);
    for option in ["--cache-size N", "-h, --help", "-V, --version"] {
        assert!(help.contains(option), "{help}");
    }
}
