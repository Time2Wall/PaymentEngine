//! One client's balances.

use rust_decimal::Decimal;

use crate::{Amount, Rejection, amount::MAX};

/// The state of a client's account.
///
/// Every operation returns the new account and leaves the old one untouched, so
/// a refused operation has nothing to undo.
#[derive(Clone, Copy, Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub struct Account {
    available: Decimal,
    held: Decimal,
    locked: bool,
}

impl Account {
    /// Funds the client can use. Negative when a disputed deposit was already
    /// spent.
    #[must_use]
    pub const fn available(&self) -> Decimal {
        self.available
    }

    /// Funds held by open disputes.
    #[must_use]
    pub const fn held(&self) -> Decimal {
        self.held
    }

    /// Available and held funds together. Derived, so the three cannot disagree.
    #[must_use]
    pub fn total(&self) -> Decimal {
        // Never saturates: both parts are within `MAX`, far below the limit of
        // `Decimal` itself.
        self.available.saturating_add(self.held)
    }

    /// Whether a chargeback has locked the account.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.locked
    }

    pub(crate) fn deposit(self, amount: Amount) -> Result<Self, Rejection> {
        self.ensure_unlocked()?;
        Self {
            available: add(self.available, amount)?,
            ..self
        }
        .within_range()
    }

    pub(crate) fn withdraw(self, amount: Amount) -> Result<Self, Rejection> {
        self.ensure_unlocked()?;
        if amount.value() > self.available {
            return Err(Rejection::InsufficientFunds);
        }
        Self {
            available: subtract(self.available, amount)?,
            ..self
        }
        .within_range()
    }

    /// Moves a disputed deposit from available to held.
    pub(crate) fn hold(self, amount: Amount) -> Result<Self, Rejection> {
        Self {
            available: subtract(self.available, amount)?,
            held: add(self.held, amount)?,
            ..self
        }
        .within_range()
    }

    /// Moves a resolved deposit from held back to available.
    pub(crate) fn release(self, amount: Amount) -> Result<Self, Rejection> {
        Self {
            available: add(self.available, amount)?,
            held: subtract(self.held, amount)?,
            ..self
        }
        .within_range()
    }

    /// Removes a held deposit and locks the account.
    pub(crate) fn charge_back(self, amount: Amount) -> Result<Self, Rejection> {
        Self {
            held: subtract(self.held, amount)?,
            locked: true,
            ..self
        }
        .within_range()
    }

    const fn ensure_unlocked(self) -> Result<(), Rejection> {
        if self.locked {
            Err(Rejection::AccountLocked)
        } else {
            Ok(())
        }
    }

    fn within_range(self) -> Result<Self, Rejection> {
        in_range(self.available)?;
        in_range(self.held)?;
        in_range(self.total())?;
        Ok(self)
    }
}

fn add(balance: Decimal, amount: Amount) -> Result<Decimal, Rejection> {
    balance
        .checked_add(amount.value())
        .ok_or(Rejection::BalanceOutOfRange)
}

fn subtract(balance: Decimal, amount: Amount) -> Result<Decimal, Rejection> {
    balance
        .checked_sub(amount.value())
        .ok_or(Rejection::BalanceOutOfRange)
}

fn in_range(balance: Decimal) -> Result<(), Rejection> {
    if balance.abs() <= MAX {
        Ok(())
    } else {
        Err(Rejection::BalanceOutOfRange)
    }
}
