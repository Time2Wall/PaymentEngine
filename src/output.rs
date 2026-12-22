//! Writes the accounts as CSV.

use std::io::{self, BufWriter, Write};

use engine::Engine;

/// Writes a header and one row per account, ordered by client.
///
/// Every field is a number or a boolean, so nothing ever needs escaping.
pub fn write_accounts(output: impl Write, engine: &Engine) -> io::Result<()> {
    let mut output = BufWriter::new(output);
    writeln!(output, "client,available,held,total,locked")?;
    for (client, account) in engine.accounts() {
        writeln!(
            output,
            "{},{:.4},{:.4},{:.4},{}",
            client.0,
            account.available(),
            account.held(),
            account.total(),
            account.is_locked()
        )?;
    }
    // Dropping the buffer would hide a failed write.
    output.flush()
}
