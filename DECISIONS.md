# Decisions

Some cases can reasonably be handled in more than one way. These are the rules this engine follows, and why. The first five are business rules, the other seven are about the server.

## 1. Only deposits can be disputed

A dispute moves money from available to held. That works for money that came in. A withdrawal has already left the account, so there is nothing to hold.

**Trade-off:** a client cannot contest a withdrawal here. In return there is one set of dispute rules, and withdrawals do not have to be kept in memory. It also means the main program does not notice a repeated withdrawal id: it relies on transaction ids being unique. The server does notice one, because a sender may repeat a row after a lost connection.

## 2. A dispute holds the full amount, even if the money is gone

If the client has already withdrawn the deposit, available goes below zero. The negative balance is what the client owes.

**Trade-off:** balances can be negative. Ignoring the dispute instead would reward anyone who withdraws quickly enough, which is the fraud that disputes exist to catch.

## 3. A locked account takes no deposits or withdrawals, but its deposits can still be disputed

After a chargeback the account rejects deposits and withdrawals. Disputes, resolves and chargebacks on its earlier deposits still apply, including new disputes, because a payer can still reverse a payment after the account is frozen.

For example, someone deposits 100 and 50 with stolen cards, and both deposits are charged back. The first chargeback locks the account. The second one still counts, so the total ends at 0. If it were ignored, the account would still show 50 that has gone back to the payer.

**Trade-off:** a locked account's balances can still change. Freezing everything would leave open disputes without an outcome, and their funds held forever.

## 4. A resolved deposit can be disputed again, a charged-back one cannot

A resolve returns the deposit to its normal state, so a new dispute is valid. A chargeback is final, because the money has been returned.

**Trade-off:** the number of disputes on one deposit is not limited.

## 5. The client must match

A dispute, resolve or chargeback that names a client other than the owner of the transaction is ignored and counted as rejected.

**Trade-off:** a partner's typing mistake is not corrected for them. Guessing the owner would let a record for one client freeze another client's money.

## 6. The server confirms a payment only when it is saved

A sender treats `ok` as final, so the server writes the payment to a SQLite database first. After a crash it starts with everything it had confirmed.

**Trade-off:** every answer waits for the disk, and the server needs one more dependency. Saving many payments in one commit keeps the wait short. The command-line program stays in memory, because its input file is still there to run again.

## 7. Only a client's newest connection counts

When a connection breaks, its last row may still be on the server while the sender repeats it on a new connection. The server refuses rows for a client from any connection older than the newest one that sent for this client. Otherwise a repeated dispute could hold the money a second time after it was released.

**Trade-off:** a client cannot use two connections at once. The alternative is an id for every dispute step, which the input format does not have.

## 8. A sender that is too fast is slowed down, not refused

Each address and each client has a rate. Above it, the server reads more slowly, so every row still gets its answer, in order. Only new connections above a limit are refused, because they carry no payments yet.

**Trade-off:** everyone behind one shared address shares its rate, and a very busy client slows down others on the same connection. Refusing rows instead would make every sender handle one more kind of failure.

## 9. Every answered row is recorded, also a refused one

The database keeps every answered row with its time, connection and answer, so each balance can be explained later. For a refused row that could not be read, only the refusal is kept, not its text, because that could contain anything.

**Trade-off:** the database grows with refused rows too, and nothing is ever deleted. Finding one client's history reads the whole table, because an index would slow down every payment.

## 10. The server takes plain CSV rows over TCP

A sender opens a connection and sends the same rows as in a file. The server and the command-line program therefore share one parser and one set of rules, and the server can be tried by hand with `nc`. Only the command-line program also accepts quotes and capital letters, because files come from many tools, while the server stores the text of each row. TCP can cut a row anywhere, so a row counts only when its line break has arrived.

**Trade-off:** the protocol is our own. Every sender has to write a client that follows the [rules for sending again](crates/server/README.md#protocol), and common tools for web services do not understand it. The header is fixed and has no version, so a new column, such as a currency, would break existing senders. There is also no login and no encryption, see [LEFT_OUT.md](LEFT_OUT.md#login).

This fits one machine and trusted senders. For outside partners, an HTTPS interface with a login and a unique key for each request would be the better choice, and files over HTTPS or SFTP for large batches. The engine would stay as it is, because it has no input or output of its own.

## 11. The server stops when the disk does not answer

If the disk does not get anything done for 30 seconds, the server ends with `E008` instead of letting every sender wait without end. No confirmed payment is lost, and the rows it could not save were never confirmed. For any other wait that takes too long, a second Ctrl-C or SIGTERM ends the server at once.

**Trade-off:** the server does not start itself again. That is the job of a service manager such as systemd, which also sees when it keeps failing. A disk that only pauses for longer than 30 seconds stops the server too, so storage with longer pauses needs a higher `disk` in `Limits`, in the server's code. And if the operating system itself is stuck on a broken disk, the process can only disappear when the system lets go of it.

## 12. A panic ends the whole server

A short outage is better than wrong balances. A panic is a mistake in the program, and the thread may have stopped halfway, for example with a payment applied but not recorded. So the whole program ends at once. Its next start restores every payment it had confirmed. Senders repeat the rows that got no answer, as after any other crash.

The alternative was to end only the connection that met the mistake and to keep using the data behind its lock. In a test with a panic made on purpose, that server confirmed a withdrawal of money it had never recorded, and then refused its own database at the next start. With the same panic, the server now ends and starts again with the right balance.

The setting is `panic = "abort"` in `Cargo.toml`, and the server does not compile without it.

**Trade-off:** one mistake disconnects everyone, not only the sender who met it, and no accounts are printed. As in decision 11, a service manager has to start the server again. If the same row causes the panic every time, the server ends each time that row is sent, until the mistake is fixed. No such row is known.
