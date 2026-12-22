//! Exposes the engine to the page in `web`, as text in and text out.

use engine::Engine;
use wasm_bindgen::prelude::wasm_bindgen;

/// One engine, driven by the page.
#[wasm_bindgen]
#[derive(Default)]
pub struct Simulator {
    engine: Engine,
}

#[wasm_bindgen]
impl Simulator {
    /// Starts with no accounts.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies one row. Returns nothing, or the code and reason it was refused.
    pub fn apply(&mut self, kind: &str, client: &str, tx: &str, amount: &str) -> String {
        let outcome = wire::parse_row([kind, client, tx, amount])
            .and_then(|transaction| Ok(self.engine.apply(transaction)?));
        outcome.map_or_else(
            |error| format!("{}: {error}", error.code()),
            |()| String::new(),
        )
    }

    /// The accounts as CSV, with a header.
    #[must_use]
    pub fn accounts(&self) -> String {
        let mut csv = Vec::new();
        // Writing to memory cannot fail, and the output is plain ASCII.
        wire::write_accounts(&mut csv, self.engine.accounts()).ok();
        String::from_utf8(csv).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_go_through_the_engine() {
        let mut simulator = Simulator::new();
        for (row, result) in [
            (["deposit", "1", "1", "100"], ""),
            (["withdrawal", "1", "2", "80"], ""),
            (["dispute", "1", "1", ""], ""),
            (["chargeback", "1", "1", ""], ""),
            (["deposit", "1", "3", "5"], "R004: the account is locked"),
            (
                ["transfer", "1", "4", "5"],
                "R001: the row is not a valid transaction",
            ),
        ] {
            let [kind, client, tx, amount] = row;
            assert_eq!(simulator.apply(kind, client, tx, amount), result, "{row:?}");
        }
        assert_eq!(
            simulator.accounts(),
            "client,available,held,total,locked\n1,-80.0000,0.0000,-80.0000,true\n"
        );
    }
}
