//! The engine's rules, one test each. `DECISIONS.md` explains the debatable ones.

use crate::{
    ClientId, Engine, Rejection,
    Rejection::{
        AccountLocked, BalanceOutOfRange, DuplicateTransaction, InsufficientFunds, UnknownDeposit,
        WrongDisputeState,
    },
    Transaction, TxId,
};

const MAX: &str = "7922816251426433759354395.0335";

fn deposit(client: u16, tx: u32, amount: &str) -> Transaction {
    Transaction::Deposit {
        client: ClientId(client),
        tx: TxId(tx),
        amount: amount.parse().unwrap(),
    }
}

fn withdrawal(client: u16, tx: u32, amount: &str) -> Transaction {
    Transaction::Withdrawal {
        client: ClientId(client),
        tx: TxId(tx),
        amount: amount.parse().unwrap(),
    }
}

fn dispute(client: u16, tx: u32) -> Transaction {
    Transaction::Dispute {
        client: ClientId(client),
        tx: TxId(tx),
    }
}

fn resolve(client: u16, tx: u32) -> Transaction {
    Transaction::Resolve {
        client: ClientId(client),
        tx: TxId(tx),
    }
}

fn chargeback(client: u16, tx: u32) -> Transaction {
    Transaction::Chargeback {
        client: ClientId(client),
        tx: TxId(tx),
    }
}

/// An engine that has accepted every given transaction.
fn engine_after(transactions: &[Transaction]) -> Engine {
    let mut engine = Engine::default();
    for transaction in transactions {
        assert_eq!(engine.apply(*transaction), Ok(()), "{transaction:?}");
    }
    engine
}

/// Checks one account's available, held and total funds, and its lock.
#[track_caller]
fn assert_account(engine: &Engine, client: u16, balances: [&str; 3], locked: bool) {
    let (_, account) = engine
        .accounts()
        .find(|(id, _)| *id == ClientId(client))
        .expect("the client has an account");
    assert_eq!(
        [account.available(), account.held(), account.total()],
        balances.map(|balance| balance.parse().unwrap()),
        "available, held, total"
    );
    assert_eq!(account.is_locked(), locked, "locked");
}

/// Checks that a transaction is refused and that nothing at all has changed.
#[track_caller]
fn assert_rejected(engine: &mut Engine, transaction: Transaction, reason: Rejection) {
    let before = engine.clone();
    assert_eq!(engine.apply(transaction), Err(reason));
    assert_eq!(*engine, before, "a rejection changes nothing");
}

#[test]
fn deposits_and_withdrawals_move_available_funds() {
    let engine = engine_after(&[
        deposit(1, 1, "1.5"),
        deposit(2, 2, "4"),
        deposit(1, 3, "2.0001"),
        withdrawal(1, 4, "0.5"),
        withdrawal(2, 5, "4"),
    ]);
    assert_account(&engine, 1, ["3.0001", "0", "3.0001"], false);
    assert_account(&engine, 2, ["0", "0", "0"], false);
}

#[test]
fn accounts_are_ordered_by_client() {
    let engine = engine_after(&[deposit(9, 1, "1"), deposit(2, 2, "1"), deposit(300, 3, "1")]);
    let clients: Vec<u16> = engine.accounts().map(|(client, _)| client.0).collect();
    assert_eq!(clients, [2, 9, 300]);
}

#[test]
fn withdrawal_above_available_funds_is_rejected() {
    let mut engine = engine_after(&[deposit(1, 1, "5"), deposit(1, 2, "3"), dispute(1, 2)]);
    // Total is 8, but only 5 of it is available.
    assert_rejected(&mut engine, withdrawal(1, 3, "5.0001"), InsufficientFunds);
}

#[test]
fn rejected_withdrawal_still_opens_an_account_for_a_new_client() {
    let mut engine = Engine::default();
    assert_eq!(engine.apply(withdrawal(1, 1, "1")), Err(InsufficientFunds));
    assert_account(&engine, 1, ["0", "0", "0"], false);
}

#[test]
fn dispute_holds_the_deposit() {
    let engine = engine_after(&[deposit(1, 1, "5"), deposit(1, 2, "3"), dispute(1, 1)]);
    assert_account(&engine, 1, ["3", "5", "8"], false);
}

#[test]
fn resolve_releases_the_deposit() {
    let engine = engine_after(&[deposit(1, 1, "5"), dispute(1, 1), resolve(1, 1)]);
    assert_account(&engine, 1, ["5", "0", "5"], false);
}

#[test]
fn chargeback_removes_the_deposit_and_locks_the_account() {
    let engine = engine_after(&[
        deposit(1, 1, "5"),
        deposit(1, 2, "3"),
        dispute(1, 1),
        chargeback(1, 1),
    ]);
    assert_account(&engine, 1, ["3", "0", "3"], true);
}

// Decision 1
#[test]
fn withdrawals_cannot_be_disputed() {
    let mut engine = engine_after(&[deposit(1, 1, "5"), withdrawal(1, 2, "3")]);
    assert_rejected(&mut engine, dispute(1, 2), UnknownDeposit);
}

// Decision 2
#[test]
fn dispute_after_the_money_was_withdrawn_makes_available_negative() {
    let mut engine = engine_after(&[deposit(1, 1, "5"), withdrawal(1, 2, "4"), dispute(1, 1)]);
    assert_account(&engine, 1, ["-4", "5", "1"], false);

    assert_eq!(engine.apply(chargeback(1, 1)), Ok(()));
    assert_account(&engine, 1, ["-4", "0", "-4"], true);
}

// Decision 3
#[test]
fn locked_account_only_finishes_open_matters() {
    let mut engine = engine_after(&[
        deposit(1, 1, "1"),
        deposit(1, 2, "2"),
        deposit(1, 3, "4"),
        dispute(1, 1),
        dispute(1, 2),
        chargeback(1, 1),
    ]);
    assert_rejected(&mut engine, deposit(1, 4, "1"), AccountLocked);
    assert_rejected(&mut engine, withdrawal(1, 5, "1"), AccountLocked);

    for transaction in [resolve(1, 2), dispute(1, 3), chargeback(1, 3)] {
        assert_eq!(engine.apply(transaction), Ok(()), "{transaction:?}");
    }
    assert_account(&engine, 1, ["2", "0", "2"], true);
}

// Decision 4
#[test]
fn resolved_deposit_can_be_disputed_again_but_a_charged_back_one_cannot() {
    let mut engine = engine_after(&[
        deposit(1, 1, "5"),
        dispute(1, 1),
        resolve(1, 1),
        dispute(1, 1),
    ]);
    assert_account(&engine, 1, ["0", "5", "5"], false);

    assert_eq!(engine.apply(chargeback(1, 1)), Ok(()));
    for transaction in [dispute(1, 1), resolve(1, 1), chargeback(1, 1)] {
        assert_rejected(&mut engine, transaction, WrongDisputeState);
    }
}

// Decision 5
#[test]
fn another_client_cannot_touch_a_deposit() {
    let mut engine = engine_after(&[deposit(1, 1, "5"), deposit(2, 2, "5")]);
    assert_rejected(&mut engine, dispute(2, 1), UnknownDeposit);

    assert_eq!(engine.apply(dispute(1, 1)), Ok(()));
    assert_rejected(&mut engine, resolve(2, 1), UnknownDeposit);
    assert_rejected(&mut engine, chargeback(2, 1), UnknownDeposit);
}

#[test]
fn unknown_deposits_are_ignored_and_open_no_account() {
    let mut engine = Engine::default();
    for transaction in [dispute(1, 1), resolve(1, 1), chargeback(1, 1)] {
        assert_rejected(&mut engine, transaction, UnknownDeposit);
    }
}

#[test]
fn dispute_steps_out_of_order_are_ignored() {
    let mut engine = engine_after(&[deposit(1, 1, "5")]);
    assert_rejected(&mut engine, resolve(1, 1), WrongDisputeState);
    assert_rejected(&mut engine, chargeback(1, 1), WrongDisputeState);

    assert_eq!(engine.apply(dispute(1, 1)), Ok(()));
    assert_rejected(&mut engine, dispute(1, 1), WrongDisputeState);
}

#[test]
fn repeated_deposit_id_is_rejected_and_keeps_the_original() {
    let mut engine = engine_after(&[deposit(1, 1, "5")]);
    assert_rejected(&mut engine, deposit(1, 1, "7"), DuplicateTransaction);

    assert_eq!(engine.apply(dispute(1, 1)), Ok(()));
    assert_account(&engine, 1, ["0", "5", "5"], false);
}

#[test]
fn rejected_deposit_still_opens_an_account_for_a_new_client() {
    let mut engine = engine_after(&[deposit(1, 1, "5")]);
    assert_eq!(engine.apply(deposit(2, 1, "7")), Err(DuplicateTransaction));
    assert_account(&engine, 2, ["0", "0", "0"], false);
}

#[test]
fn rejected_deposit_cannot_be_disputed() {
    let mut engine = engine_after(&[deposit(1, 1, MAX)]);
    assert_rejected(&mut engine, deposit(1, 2, "0.0001"), BalanceOutOfRange);
    assert_rejected(&mut engine, dispute(1, 2), UnknownDeposit);
}

#[test]
fn balances_stay_exact_up_to_the_limit() {
    let engine = engine_after(&[
        deposit(1, 1, "7922816251426433759354395.0334"),
        deposit(1, 2, "0.0001"),
        withdrawal(1, 3, "0.0002"),
    ]);
    let balance = "7922816251426433759354395.0333";
    assert_account(&engine, 1, [balance, "0", balance], false);
}

#[test]
fn total_and_held_funds_are_limited_too() {
    // Available is empty, but the total is already at the limit.
    let mut engine = engine_after(&[deposit(1, 1, MAX), dispute(1, 1)]);
    assert_rejected(&mut engine, deposit(1, 2, "0.0001"), BalanceOutOfRange);

    // The total is small, but holding both deposits would pass the limit.
    let mut engine = engine_after(&[
        deposit(1, 1, MAX),
        withdrawal(1, 2, MAX),
        deposit(1, 3, MAX),
        dispute(1, 1),
    ]);
    assert_rejected(&mut engine, dispute(1, 3), BalanceOutOfRange);
}

#[test]
fn negative_balances_are_limited_too() {
    let mut engine = engine_after(&[
        deposit(1, 1, MAX),
        withdrawal(1, 2, MAX),
        deposit(1, 3, "0.0005"),
        withdrawal(1, 4, "0.0005"),
        dispute(1, 1),
        chargeback(1, 1),
    ]);
    assert_rejected(&mut engine, dispute(1, 3), BalanceOutOfRange);
}

#[test]
fn rejection_codes_are_stable() {
    let codes = [
        Rejection::InvalidAmount,
        InsufficientFunds,
        AccountLocked,
        DuplicateTransaction,
        UnknownDeposit,
        WrongDisputeState,
        BalanceOutOfRange,
    ]
    .map(Rejection::code);
    assert_eq!(
        codes,
        ["R002", "R003", "R004", "R005", "R006", "R007", "R008"]
    );
}
