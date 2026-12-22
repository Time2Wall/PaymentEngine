//! Applies transactions to client accounts.
//!
//! The crate does no input or output. Callers feed it [`Transaction`]s one at a
//! time and read the [`Account`]s when they are done.
//!
//! Types that carry money or identify a client have no `Debug` implementation
//! outside tests, so printing one by accident does not compile:
//!
//! ```compile_fail,E0277
//! println!("{:?}", engine::ClientId(1));
//! ```

mod account;
mod amount;
mod engine;
mod rejection;
#[cfg(test)]
mod tests;
mod transaction;

pub use account::Account;
pub use amount::Amount;
pub use engine::Engine;
pub use rejection::Rejection;
pub use rust_decimal::Decimal;
pub use transaction::{ClientId, Transaction, TxId};
