//! Routes transactions to accounts and keeps the deposits that can be disputed.

use std::collections::{BTreeMap, HashMap, hash_map::Entry};

use crate::{Account, Amount, ClientId, Rejection, Transaction, TxId};

/// Where a deposit stands. `ChargedBack` is final.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
enum DisputeState {
    Clear,
    Disputed,
    ChargedBack,
}

/// What a later dispute needs to know about an accepted deposit.
#[cfg_attr(test, derive(Clone, Debug, PartialEq))]
struct Deposit {
    client: ClientId,
    amount: Amount,
    state: DisputeState,
}

/// Holds all accounts and applies transactions to them in order.
///
/// Memory grows with the number of accepted deposits, because any of them can
/// still be disputed. Withdrawals are not kept, so a repeated withdrawal id is not
/// noticed; the input guarantees that ids are unique.
#[derive(Default)]
#[cfg_attr(test, derive(Clone, Debug, PartialEq))]
pub struct Engine {
    accounts: BTreeMap<ClientId, Account>,
    deposits: HashMap<TxId, Deposit>,
}

impl Engine {
    /// Applies one transaction.
    ///
    /// # Errors
    ///
    /// Returns the reason when the transaction is refused. No balance, lock or
    /// deposit has changed then, although a deposit or withdrawal for a new
    /// client still opens an empty account.
    pub fn apply(&mut self, transaction: Transaction) -> Result<(), Rejection> {
        use DisputeState::{ChargedBack, Clear, Disputed};

        match transaction {
            Transaction::Deposit { client, tx, amount } => self.deposit(client, tx, amount),
            Transaction::Withdrawal { client, amount, .. } => self.withdraw(client, amount),
            Transaction::Dispute { client, tx } => {
                self.move_deposit(client, tx, (Clear, Disputed), Account::hold)
            }
            Transaction::Resolve { client, tx } => {
                self.move_deposit(client, tx, (Disputed, Clear), Account::release)
            }
            Transaction::Chargeback { client, tx } => {
                self.move_deposit(client, tx, (Disputed, ChargedBack), Account::charge_back)
            }
        }
    }

    /// All accounts, ordered by client.
    pub fn accounts(&self) -> impl Iterator<Item = (ClientId, Account)> {
        self.accounts
            .iter()
            .map(|(client, account)| (*client, *account))
    }

    fn deposit(&mut self, client: ClientId, tx: TxId, amount: Amount) -> Result<(), Rejection> {
        let account = self.accounts.entry(client).or_default();
        let Entry::Vacant(slot) = self.deposits.entry(tx) else {
            return Err(Rejection::DuplicateTransaction);
        };
        *account = account.deposit(amount)?;
        slot.insert(Deposit {
            client,
            amount,
            state: DisputeState::Clear,
        });
        Ok(())
    }

    fn withdraw(&mut self, client: ClientId, amount: Amount) -> Result<(), Rejection> {
        let account = self.accounts.entry(client).or_default();
        *account = account.withdraw(amount)?;
        Ok(())
    }

    /// Takes a deposit from one dispute state to the next and moves its funds.
    fn move_deposit(
        &mut self,
        client: ClientId,
        tx: TxId,
        (from, to): (DisputeState, DisputeState),
        move_funds: fn(Account, Amount) -> Result<Account, Rejection>,
    ) -> Result<(), Rejection> {
        let deposit = self
            .deposits
            .get_mut(&tx)
            .filter(|deposit| deposit.client == client)
            .ok_or(Rejection::UnknownDeposit)?;
        if deposit.state != from {
            return Err(Rejection::WrongDisputeState);
        }
        // The deposit exists, so its account does too and nothing is created.
        let account = self.accounts.entry(client).or_default();
        *account = move_funds(*account, deposit.amount)?;
        deposit.state = to;
        Ok(())
    }
}
