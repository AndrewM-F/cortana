use assert_cmd::Command;
use tempfile::tempdir;

#[test]
fn help_and_version_start_without_configuration() {
    let directory = tempdir().unwrap();
    let config = directory.path().join("missing.toml");
    for argument in ["--help", "--version"] {
        Command::cargo_bin("cortana")
            .unwrap()
            .arg("--config")
            .arg(&config)
            .arg(argument)
            .assert()
            .success();
    }
    assert!(!config.exists());
}

#[cfg(windows)]
#[test]
fn windows_cli_reserves_stack_for_the_complete_command_parser() {
    let executable = std::fs::read(assert_cmd::cargo::cargo_bin("cortana")).unwrap();
    assert_eq!(&executable[..2], b"MZ");
    let pe_offset = u32::from_le_bytes(executable[0x3c..0x40].try_into().unwrap()) as usize;
    assert_eq!(&executable[pe_offset..pe_offset + 4], b"PE\0\0");
    let optional_header = pe_offset + 24;
    let magic = u16::from_le_bytes(
        executable[optional_header..optional_header + 2]
            .try_into()
            .unwrap(),
    );
    assert_eq!(magic, 0x20b, "supported Windows builds use PE32+");
    let stack = optional_header + 72;
    let reserve = u64::from_le_bytes(executable[stack..stack + 8].try_into().unwrap());
    assert!(
        reserve >= 4 * 1024 * 1024,
        "stack reserve is {reserve} bytes"
    );
}
