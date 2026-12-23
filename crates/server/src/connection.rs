//! One sender: reads rows, applies them and answers each one.

use std::{io, str};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpStream, tcp::WriteHalf},
    sync::watch,
    time::{sleep, timeout},
};
use wire::RowError;

use crate::{Limits, ledger::Ledger, pace::Sender};

/// Bytes that are read and ignored after the last answer.
const DISCARD: u64 = 1024 * 1024;

/// Serves one sender until it finishes, breaks the protocol or is told to stop.
///
/// Every row is answered in order with its number and `ok` or a code, so the
/// sender knows how far it got. A newer connection has a higher `number`.
pub async fn serve(
    mut stream: TcpStream,
    number: i64,
    sender: Sender,
    ledger: &Ledger,
    limits: Limits,
    mut stop: watch::Receiver<bool>,
) -> io::Result<()> {
    // Answers are small. Without this, the system holds some back to send more at once.
    stream.set_nodelay(true)?;
    let (input, mut output) = stream.split();
    // All answers wait for the same commit, so the buffer also limits how much one
    // sender can put into it.
    let mut input = BufReader::with_capacity(1024, input);
    let mut line = Vec::new();
    let mut replies = Vec::new();
    let mut header_seen = false;
    let mut refused = None;
    let mut record: u64 = 0;

    loop {
        // Answer in batches, but never make the sender wait for an answer.
        if !input.buffer().contains(&b'\n') {
            send(&mut output, &mut replies, ledger, &limits).await?;
        }

        line.clear();
        // One more than allowed, to tell a line that fits from one that does not.
        let mut limited = (&mut input).take(limits.line_length.saturating_add(1));
        tokio::select! {
            biased;
            _ = stop.wait_for(|stop| *stop) => break,
            // The limit is for the whole line, so sending it byte by byte does not
            // extend it.
            read = timeout(limits.idle, limited.read_until(b'\n', &mut line)) => read??,
        };

        let complete = line.ends_with(b"\n");
        if !complete && limited.limit() == 0 {
            refused = Some("E005");
            break;
        }
        // A line that is not UTF-8 becomes one that is not a transaction.
        let text = str::from_utf8(&line).unwrap_or_default();
        let fields = text.split(',');
        // The connection may have broken in the middle of an amount, so a last
        // line without its end is never applied.
        let transaction = if complete {
            wire::parse_row(fields.clone())
        } else {
            Err(RowError::Unreadable)
        };

        let mut wait = sender.next(limits.address_rate);
        if let Ok(transaction) = transaction {
            wait = wait.max(ledger.pace(number, transaction, limits.client_rate));
        }
        if !wait.is_zero() {
            send(&mut output, &mut replies, ledger, &limits).await?;
            tokio::select! {
                _ = stop.wait_for(|stop| *stop) => break,
                () = sleep(wait) => {}
            }
        }

        if line.trim_ascii().is_empty() {
            if complete {
                continue;
            }
            break;
        }
        if !header_seen {
            if !fields.map(str::trim).eq(wire::HEADER) {
                refused = Some("E003");
                break;
            }
            header_seen = true;
            continue;
        }

        record = record.saturating_add(1);
        let answer = match transaction {
            Ok(transaction) => ledger.apply(number, transaction, text),
            Err(error) => {
                ledger.record_answer(number, None, error.code());
                error.code()
            }
        };
        replies.extend_from_slice(format!("{record},{answer}\n").as_bytes());
    }

    if let Some(code) = refused {
        replies.extend_from_slice(format!("{code}\n").as_bytes());
    }
    send(&mut output, &mut replies, ledger, &limits).await?;
    output.shutdown().await?;
    // Closing with unread input would reset the connection, and the sender could
    // lose answers that are still on their way. Read on for a moment instead.
    let rest = async {
        let mut some = (&mut input).take(DISCARD);
        tokio::io::copy(&mut some, &mut tokio::io::sink()).await?;
        if some.limit() == 0 {
            // Reading more would only cost time. The sender can still read its answers.
            std::future::pending::<()>().await;
        }
        io::Result::Ok(())
    };
    timeout(limits.linger, rest).await.ok();

    refused.map_or(Ok(()), |_| Err(io::ErrorKind::InvalidData.into()))
}

/// Sends the waiting replies, once what they promise is on disk. A sender that does
/// not read them is given up on.
async fn send(
    output: &mut WriteHalf<'_>,
    replies: &mut Vec<u8>,
    ledger: &Ledger,
    limits: &Limits,
) -> io::Result<()> {
    if replies.is_empty() {
        return Ok(());
    }
    ledger.saved().await?;
    timeout(limits.idle, output.write_all(replies)).await??;
    replies.clear();
    Ok(())
}
