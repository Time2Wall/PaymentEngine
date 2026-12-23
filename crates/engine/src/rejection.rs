//! Why a transaction was not applied.

use thiserror::Error;

/// The reason a transaction was refused.
///
/// Messages and codes never include amounts or ids, so they are safe to log.
/// Codes are stable. R001 is left for records a caller cannot read at all, and R009
/// for the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Error)]
pub enum Rejection {
    /// The amount is missing, malformed, not positive, too precise or too large.
    #[error("the amount is not a positive number in range with at most four decimal places")]
    InvalidAmount,
    /// A withdrawal asks for more than the client has available.
    #[error("the available funds are too low")]
    InsufficientFunds,
    /// The account was locked by a chargeback.
    #[error("the account is locked")]
    AccountLocked,
    /// A transaction with this id was applied before.
    #[error("a transaction with this id was already applied")]
    DuplicateTransaction,
    /// No accepted deposit of this client has the referenced transaction id.
    #[error("the client has no deposit with this transaction id")]
    UnknownDeposit,
    /// The deposit is not in the state that the transaction requires.
    #[error("the deposit's dispute state does not allow this")]
    WrongDisputeState,
    /// A balance would become too large to be stored exactly.
    #[error("a balance would exceed the supported range")]
    BalanceOutOfRange,
}

impl Rejection {
    /// A stable identifier for reports.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidAmount => "R002",
            Self::InsufficientFunds => "R003",
            Self::AccountLocked => "R004",
            Self::DuplicateTransaction => "R005",
            Self::UnknownDeposit => "R006",
            Self::WrongDisputeState => "R007",
            Self::BalanceOutOfRange => "R008",
        }
    }
}
