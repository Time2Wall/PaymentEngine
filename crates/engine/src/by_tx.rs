//! A table by transaction id that never stops for long.

use std::collections::{HashMap, hash_map::Entry};

use crate::TxId;

/// More parts make each pause shorter. An empty part takes 48 bytes.
const PARTS: usize = 256;

/// Values by transaction id, split into many small tables.
///
/// A table that is full moves everything it holds into a larger one. With one large
/// table, a single transaction would have to wait for all of that.
#[cfg_attr(test, derive(Clone, Debug, PartialEq))]
pub struct ByTx<V>(Box<[HashMap<TxId, V>]>);

impl<V> Default for ByTx<V> {
    fn default() -> Self {
        Self((0..PARTS).map(|_| HashMap::new()).collect())
    }
}

impl<V> ByTx<V> {
    /// The place for this id, taken or free.
    pub fn entry(&mut self, tx: TxId) -> Entry<'_, TxId, V> {
        self.part(tx).entry(tx)
    }

    /// The value of this id, if there is one.
    pub fn get_mut(&mut self, tx: TxId) -> Option<&mut V> {
        self.part(tx).get_mut(&tx)
    }

    #[expect(clippy::indexing_slicing, reason = "one byte is below `PARTS`")]
    fn part(&mut self, tx: TxId) -> &mut HashMap<TxId, V> {
        // Multiplying by 2^32 divided by the golden ratio also spreads ids that are
        // the same distance apart. The first byte depends on the whole id.
        let [part, ..] = tx.0.wrapping_mul(0x9E37_79B9).to_be_bytes();
        &mut self.0[usize::from(part)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_in_any_regular_order_fill_all_parts_evenly() {
        for step in [1, 2, 10, 16, 256, 1_000, 65_536] {
            let mut table = ByTx::default();
            for number in 0..25_600 {
                table.entry(TxId(number * step)).or_insert(0_u8);
            }
            let sizes = table.0.iter().map(HashMap::len);
            assert_eq!(sizes.clone().sum::<usize>(), 25_600, "{step}");
            // 100 on average.
            assert!(sizes.max() < Some(200), "{step}");
        }
    }
}
