//! Every line that the tests expect on standard error.
//!
//! The tests that run a program check its log against this list, so a new message fails
//! the build until someone has added it here and made sure that it holds no payment data.

/// `#` stands for a whole number. The comments say what each number counts.
const ALLOWED: &[&str] = &[
    // The address that the server's owner chose.
    "listening on #.#.#.#:#",
    // Connections, not who they belong to.
    "# connections finished, # failed",
    // After the code: skipped rows, all rows, and the position of the first one.
    "R#: skipped # of # records, first at data record #: the row is not a valid transaction",
    "R#: skipped # of # records, first at data record #: the amount is not a positive number in range with at most four decimal places",
    "R#: skipped # of # records, first at data record #: the available funds are too low",
    "R#: skipped # of # records, first at data record #: the account is locked",
    "R#: skipped # of # records, first at data record #: a transaction with this id was already applied",
    "R#: skipped # of # records, first at data record #: the client has no deposit with this transaction id",
    "R#: skipped # of # records, first at data record #: the deposit's dispute state does not allow this",
    "R#: skipped # of # records, first at data record #: a balance would exceed the supported range",
    // Fixed text, and a cause from a fixed list of the operating system or SQLite.
    "E#: expected one argument, the path of a CSV file",
    "E#: expected an address and a database file, such as #.#.#.#:# payments.db",
    "E#: the input file cannot be read: entity not found",
    "E#: the input file cannot be read: is a directory",
    "E#: the first line must be: type, client, tx, amount",
    "E#: the output cannot be written: no storage space",
    "E#: the server cannot start: address in use",
    "E#: some connections have to wait: Too many open files (os error #)",
    "E#: the database cannot be used: Error code #: database is locked",
    "E#: the database cannot be used: Error code #: unable to open database file",
    "E#: the database cannot be used: it holds something this program did not write",
    "E#: the database cannot be used: the disk does not answer",
];

/// Fails when a line is not on the list.
#[track_caller]
pub fn check(log: &str) {
    for line in log.lines() {
        let mut shape = String::new();
        for character in line.chars() {
            if !character.is_ascii_digit() {
                shape.push(character);
            } else if !shape.ends_with('#') {
                shape.push('#');
            }
        }
        assert!(
            ALLOWED.contains(&shape.as_str()),
            "not an allowed log line: {line}"
        );
    }
}
