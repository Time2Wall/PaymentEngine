# Left out on purpose

The server was built for one machine and for senders that can be trusted. These parts are missing by choice, not by mistake. Each one says what that means today and what it would take to add.

## A standby server

**Today:** if the machine fails, its clients wait until the server runs again. After a crash of the program alone, a restart takes about a second for every million records. Clients on other servers notice nothing.

**Why:** two servers must never accept payments for the same client at once. Making sure of that needs a third party that decides who is in charge, which is a larger system than the one it would protect.

**To add it:** copy the database to a second machine as it is written (see below), and let a person or a service manager start the second server only after the first has stopped for certain.

## A second copy of the database

**Today:** there is one file on one disk. A crash or a power cut loses nothing that was confirmed, but a broken disk loses everything since the last copy.

**Why:** it belongs to the machine and not to the program, for example as a mirrored disk or a copy of the file made after a stop.

**To add it:** send the write-ahead log of SQLite to another machine. Tools for that exist, but they open the database while the server runs. The server now locks the file for itself, which also keeps a second server away, so another guard has to take over that job first. The last moments before a failure could still be missing, unless every answer also waits for the second machine.

## Login

**Today:** anyone who can connect can send for any client, so the server listens on its own machine only unless told otherwise.

**Why:** the input format has no place for a name or a key, and the task does not ask for one.

**To add it:** give each sender a certificate or a key, and a list of the clients it may send for. The check belongs before the first row of a connection.

## Encryption

**Today:** rows and answers cross the network as plain text, and the database is a plain file that only its owner can read.

**Why:** on one machine nothing leaves it. Certificates have to be issued and renewed, which only makes sense for a real installation.

**To add it:** put a TLS proxy in front of the server. It must run on the same machine, and the server would then see every sender under one address, so the limits for each address have to move to the proxy and be raised in the server's code. For the file, use an encrypted disk.

## Proof that nobody changed the records

**Today:** the database refuses `UPDATE` and `DELETE` on its records, which stops mistakes. Someone who may write to the file can still replace records or remove that protection.

**Why:** real proof needs a place that this person cannot reach.

**To add it:** store with each record a checksum that includes the one before it, and send the newest checksum to another system now and then.
