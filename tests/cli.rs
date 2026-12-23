//! Runs the real program against the files in `tests/fixtures`.

mod log;

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Writes input that a fixture file cannot show clearly.
fn temporary(name: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::write(&path, content).unwrap();
    path
}

fn program() -> Command {
    Command::new(env!("CARGO_BIN_EXE_payments-engine"))
}

fn run(input: &Path) -> Output {
    program().arg(input).output().unwrap()
}

fn stderr(output: &Output) -> String {
    let log = String::from_utf8(output.stderr.clone()).unwrap();
    log::check(&log);
    log
}

#[track_caller]
fn assert_accounts(output: &Output, expected: &str) {
    let expected = fs::read_to_string(fixture(expected)).unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    assert_eq!(output.status.code(), Some(0));
}

#[track_caller]
fn assert_fatal(output: &Output, code: &str, status: i32) {
    assert_eq!(output.status.code(), Some(status));
    assert!(stderr(output).starts_with(code), "{}", stderr(output));
    assert!(output.stdout.is_empty(), "no partial result");
}

#[test]
fn fixtures_give_the_expected_accounts() {
    for name in [
        "movements",
        "disputes",
        "spacing",
        "quotes",
        "letter_case",
        "header_only",
        "bad_rows",
    ] {
        let output = run(&fixture(&format!("{name}.csv")));
        assert_accounts(&output, &format!("{name}.expected.csv"));
    }
}

#[test]
fn windows_line_endings_and_a_missing_last_newline_are_accepted() {
    let text = fs::read_to_string(fixture("disputes.csv")).unwrap();
    let input = temporary("crlf.csv", text.trim_end().replace('\n', "\r\n"));
    assert_accounts(&run(&input), "disputes.expected.csv");
}

#[test]
fn a_line_that_is_too_long_is_skipped_as_a_whole() {
    let padding = " ".repeat(2_000);
    let zeros = "0".repeat(2_000);
    let rows = format!(
        "type,client,tx,amount
deposit,1,1,5
deposit,1,2,5{padding}
deposit,1,3,1.{zeros}
dispute,1,1{padding}
deposit,1,4,2
"
    );
    let output = run(&temporary("long_lines.csv", rows));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "client,available,held,total,locked\n1,7.0000,0.0000,7.0000,false\n"
    );
    assert!(stderr(&output).starts_with("R001: skipped 3 of 5 records, first at data record 2"));

    let header = format!("type,client,tx,amount{padding}\n");
    assert_fatal(&run(&temporary("long_header.csv", header)), "E003", 1);
}

#[test]
fn a_clean_run_prints_nothing_to_stderr() {
    assert_eq!(stderr(&run(&fixture("header_only.csv"))), "");
}

#[test]
fn skipped_rows_are_counted_by_reason() {
    assert_eq!(
        stderr(&run(&fixture("bad_rows.csv"))),
        "\
R001: skipped 7 of 16 records, first at data record 2: the row is not a valid transaction
R002: skipped 3 of 16 records, first at data record 9: the amount is not a positive number in range with at most four decimal places
R003: skipped 1 of 16 records, first at data record 12: the available funds are too low
R005: skipped 1 of 16 records, first at data record 15: a transaction with this id was already applied
R006: skipped 1 of 16 records, first at data record 13: the client has no deposit with this transaction id
R007: skipped 1 of 16 records, first at data record 14: the deposit's dispute state does not allow this
"
    );
}

#[test]
fn log_never_repeats_input() {
    // Each value appears nowhere else, so finding one means that input leaked.
    let input = temporary(
        "leak.csv",
        "type,client,tx,amount
deposit,54321,987654321,31337.4242
withdrawal,54321,987654322,41414.4343
deposit,54321,987654323,secret-amount
deposit,secret-client,987654324,1
secret-type,54321,987654325,1
deposit,54321,987654321,31337.4242
dispute,54321,987654326,
dispute,54321,987654321,
chargeback,54321,987654321,
resolve,54321,987654321,
deposit,54321,987654327,31337.4242
",
    );
    let stderr = stderr(&run(&input));
    assert_eq!(stderr.lines().count(), 7, "{stderr}");
    for value in [
        "54321", "98765432", "31337", "41414", "4242", "4343", "secret",
    ] {
        assert!(!stderr.contains(value), "{value} leaked: {stderr}");
    }

    let header = temporary("leak_header.csv", "secret,54321\n");
    let missing = Path::new("secret-54321.csv");
    for output in [run(&header), run(missing)] {
        let stderr = self::stderr(&output);
        assert!(
            !stderr.contains("secret") && !stderr.contains("54321"),
            "{stderr}"
        );
    }
}

#[test]
fn wrong_usage_is_e001() {
    assert_fatal(&program().output().unwrap(), "E001", 2);
    assert_fatal(&program().args(["a", "b"]).output().unwrap(), "E001", 2);
}

#[test]
fn unreadable_input_is_e002() {
    assert_fatal(&run(Path::new("does-not-exist.csv")), "E002", 1);
    // A directory opens, but the first read fails.
    assert_fatal(&run(&fixture("")), "E002", 1);
}

#[test]
fn wrong_header_is_e003() {
    for (name, content) in [
        ("empty.csv", ""),
        ("no_header.csv", "deposit,1,1,5\n"),
        ("order.csv", "client,type,tx,amount\n"),
        ("extra_column.csv", "type,client,tx,amount,note\n"),
    ] {
        assert_fatal(&run(&temporary(name, content)), "E003", 1);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn failed_output_is_e004() {
    let full_disk = fs::File::options().write(true).open("/dev/full").unwrap();
    let output = program()
        .arg(fixture("movements.csv"))
        .stdout(full_disk)
        .output()
        .unwrap();
    assert_fatal(&output, "E004", 1);
}

#[test]
fn closed_pipe_ends_quietly() {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let output = program()
        .arg(fixture("header_only.csv"))
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stderr(&output), "");
}
