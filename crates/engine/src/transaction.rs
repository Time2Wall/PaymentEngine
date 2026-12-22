//! What the engine accepts.

use crate::Amount;

/// Identifies a client.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(test, derive(Debug))]
pub struct ClientId(pub u16);

/// Identifies a transaction.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(test, derive(Debug))]
pub struct TxId(pub u32);

/// One instruction. Only the variants that move new money carry an amount, so a
/// dispute with an amount, or a deposit without one, cannot be expressed.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug))]
#[expect(missing_docs, reason = "the fields are named after their types")]
pub enum Transaction {
    /// Credits the client's account.
    Deposit {
        client: ClientId,
        tx: TxId,
        amount: Amount,
    },
    /// Debits the client's account.
    Withdrawal {
        client: ClientId,
        tx: TxId,
        amount: Amount,
    },
    /// Holds the funds of an earlier deposit while a claim is examined.
    Dispute { client: ClientId, tx: TxId },
    /// Ends a dispute in favour of the deposit and releases its funds.
    Resolve { client: ClientId, tx: TxId },
    /// Ends a dispute by returning the deposit, and locks the account.
    Chargeback { client: ClientId, tx: TxId },
}

impl Transaction {
    /// The client whose account the transaction concerns.
    #[must_use]
    pub const fn client(&self) -> ClientId {
        match self {
            Self::Deposit { client, .. }
            | Self::Withdrawal { client, .. }
            | Self::Dispute { client, .. }
            | Self::Resolve { client, .. }
            | Self::Chargeback { client, .. } => *client,
        }
    }
}
