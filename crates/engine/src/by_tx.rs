//! A table by transaction id that never stops for long.

use std::{
    collections::{HashMap, hash_map::Entry},
    hash::{BuildHasher, RandomState},
};

use crate::TxId;

/// More parts make each pause shorter. An empty part takes 48 bytes.
const PARTS: usize = 256;

/// Values by transaction id, split into many small tables.
///
/// A table that is full moves everything it holds into a larger one. With one large
/// table, a single transaction would have to wait for all of that.
#[cfg_attr(test, derive(Clone, Debug))]
pub struct ByTx<V> {
    parts: Box<[HashMap<TxId, V>]>,
    /// Chooses the part. It differs in every run, so nobody can pick ids that all go
    /// into the same one.
    hasher: RandomState,
}

impl<V> Default for ByTx<V> {
    fn default() -> Self {
        Self {
            parts: (0..PARTS).map(|_| HashMap::new()).collect(),
            hasher: RandomState::new(),
        }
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
        let [part, ..] = self.hasher.hash_one(tx).to_be_bytes();
        &mut self.parts[usize::from(part)]
    }
}

#[cfg(test)]
impl<V: PartialEq> PartialEq for ByTx<V> {
    fn eq(&self, other: &Self) -> bool {
        self.parts == other.parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nobody_can_know_which_part_an_id_goes_into() {
        let filled = || {
            let mut table = ByTx::default();
            for number in 0..1_000 {
                table.entry(TxId(number)).or_insert(0_u8);
            }
            table
        };
        assert_ne!(filled(), filled());
    }

    #[test]
    fn ids_fill_all_parts_evenly() {
        for step in [1, 2, 10, 16, 256, 1_000, 65_536] {
            let mut table = ByTx::default();
            for number in 0..25_600 {
                table.entry(TxId(number * step)).or_insert(0_u8);
            }
            let sizes = table.parts.iter().map(HashMap::len);
            assert_eq!(sizes.clone().sum::<usize>(), 25_600, "{step}");
            // 100 on average.
            assert!(sizes.max() < Some(200), "{step}");
        }
    }
}
