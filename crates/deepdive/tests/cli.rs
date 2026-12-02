use deepdive::cli::parse;

#[test]
fn unknown_option_is_error_with_exit_code_2() {
    for bad in [
        &["--bogus"][..],
        &["--demo-files"],
        &["--demo-files", "abc"],
        &["--demo-files", "0"],
        &["--delay", "-1"],
        &["--delay", "nan"],
        &["--lang", "xx"],
        &["--screenshot"],
        &["stray"],
    ] {
        assert!(
            parse(bad.iter().map(|s| s.to_string())).is_err(),
            "{bad:?} must be refused"
        );
    }
    // the program ends with 2 and prints the help on stderr (nothing on stdout)
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_deepdive"))
        .arg("--bogus")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown option --bogus") && err.contains("USAGE"), "{err}");
    assert!(out.stdout.is_empty());
}
