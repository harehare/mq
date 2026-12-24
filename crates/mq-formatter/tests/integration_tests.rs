//! Formatter integration tests.
#![cfg(feature = "cli")]

use assert_cmd::cargo;

#[test]
fn test_stdin_stdout_formats_and_prints_to_stdout() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq-fmt");

    cmd.arg("-")
        .write_stdin("def foo():1;")
        .assert()
        .success()
        .stdout("def foo(): 1;");

    Ok(())
}

#[test]
fn test_stdin_check_passes_when_already_formatted() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq-fmt");

    cmd.arg("--check")
        .arg("-")
        .write_stdin("def foo(): 1;\n")
        .assert()
        .success()
        .stdout("");

    Ok(())
}

#[test]
fn test_stdin_check_fails_when_not_formatted() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq-fmt");

    cmd.arg("--check")
        .arg("-")
        .write_stdin("def foo():1;")
        .assert()
        .failure()
        .code(1);

    Ok(())
}

#[rstest::rstest]
#[case("# header")]
#[case("\u{feff}# header")]
#[case("# first\r# second")]
#[case("  # first  \r\n\t# second\r\n\r\n")]
#[case(" \t\r\n  ")]
fn trivia_only_input_is_unchanged(#[case] input: &str) {
    cargo::cargo_bin_cmd!("mq-fmt")
        .arg("-")
        .write_stdin(input)
        .assert()
        .success()
        .stdout(input.to_owned());
    cargo::cargo_bin_cmd!("mq-fmt")
        .args(["--check", "-"])
        .write_stdin(input)
        .assert()
        .success();
}

#[test]
fn comment_before_invalid_code_still_fails() {
    cargo::cargo_bin_cmd!("mq-fmt")
        .arg("-")
        .write_stdin("# header\rdef broken(")
        .assert()
        .failure();
}

#[test]
fn hash_in_string_is_formatted_as_code() {
    cargo::cargo_bin_cmd!("mq-fmt")
        .arg("-")
        .write_stdin(r##""# header"|upcase()"##)
        .assert()
        .success()
        .stdout(r##""# header" | upcase()"##);
}

#[test]
fn test_bundled_mq_files_format_idempotently() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../mq-lang");
    let paths = ["builtin.mq", "builtin_tests.mq", "modules/*.mq"]
        .iter()
        .flat_map(|pattern| glob::glob(&format!("{root}/{pattern}")).unwrap())
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    assert!(paths.len() > 2, "no bundled .mq files found under {root}");

    for max_width in [None, Some(60)] {
        let config = mq_formatter::FormatterConfig {
            max_width,
            ..Default::default()
        };
        for path in &paths {
            let code = std::fs::read_to_string(path).unwrap();
            let formatted = mq_formatter::Formatter::new(Some(config.clone()))
                .format(&code)
                .unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
            let (_, errors) = mq_syntax::parse_recovery(&formatted);
            assert!(
                !errors.has_errors(),
                "{}: formatted output does not parse",
                path.display()
            );
            let again = mq_formatter::Formatter::new(Some(config.clone()))
                .format(&formatted)
                .unwrap();
            assert_eq!(
                again,
                formatted,
                "{}: not idempotent (max_width={max_width:?})",
                path.display()
            );
        }
    }
}

#[test]
fn test_commented_postfix_key_access_keeps_adjacency() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = cargo::cargo_bin_cmd!("mq-fmt");

    cmd.arg("-")
        .write_stdin("# lookup\nd.key")
        .assert()
        .success()
        .stdout("# lookup\nd.key\n");

    Ok(())
}

#[rstest::rstest]
#[case::formatted("def foo(): 1;\n", 0)]
#[case::unformatted("def foo():1;", 1)]
fn test_check_directory(#[case] content: &str, #[case] code: i32) -> Result<(), Box<dyn std::error::Error>> {
    // Glob metacharacters in the directory name are taken literally.
    let dir = std::env::temp_dir().join(format!("mq-fmt-[{}]-{code}", std::process::id()));
    std::fs::create_dir_all(dir.join("nested.mq"))?;
    std::fs::write(dir.join("nested.mq/a.mq"), content)?;

    let assert = cargo::cargo_bin_cmd!("mq-fmt").arg("--check").arg(&dir).assert();
    std::fs::remove_dir_all(&dir)?;
    assert.code(code);

    Ok(())
}
