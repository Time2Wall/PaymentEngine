//! Everything the server writes to standard error.

use std::{
    fmt,
    io::{self, ErrorKind, Write},
    net::SocketAddr,
};

use crate::DatabaseError;

/// One message. None has room for text, amounts or ids. Keep it that way: tests see
/// only the messages they cause.
pub enum Message {
    /// The server accepts connections on this address, chosen by its owner.
    Listening(SocketAddr),
    /// How many connections ended normally, and how many did not.
    Finished(u64, u64),
    /// E001: the arguments cannot be used.
    Usage,
    /// E004: the accounts could not be printed.
    Output(ErrorKind),
    /// E006: the server cannot start.
    Start(ErrorKind),
    /// E007: new connections have to wait. Holds the system's error number.
    Accept(i32),
    /// E008: the database cannot be used.
    Database(DatabaseError),
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Listening(address) => write!(f, "listening on {address}"),
            Self::Finished(finished, failed) => {
                write!(f, "{finished} connections finished, {failed} failed")
            }
            Self::Usage => f.write_str(
                "E001: expected an address and a database file, such as 127.0.0.1:7878 payments.db",
            ),
            Self::Output(cause) => write!(f, "E004: the output cannot be written: {cause}"),
            Self::Start(cause) => write!(f, "E006: the server cannot start: {cause}"),
            Self::Accept(number) => {
                let cause = io::Error::from_raw_os_error(*number);
                write!(f, "E007: some connections have to wait: {cause}")
            }
            Self::Database(cause) => write!(f, "E008: the database cannot be used: {cause}"),
        }
    }
}

/// Writes one message. A closed standard error must not stop the server.
#[expect(clippy::disallowed_methods, reason = "the only place that may log")]
pub fn log(message: &Message) {
    writeln!(io::stderr(), "{message}").ok();
}
