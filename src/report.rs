//! Counts the rows that were skipped.

use std::{collections::BTreeMap, fmt};

use crate::error::RowError;

/// How often each reason occurred, and where to look first.
#[derive(Default)]
pub struct Report {
    records: u64,
    skipped: BTreeMap<RowError, Skipped>,
}

struct Skipped {
    count: u64,
    first_record: u64,
}

impl Report {
    /// Counts the next record and, if it was skipped, the reason.
    pub fn record(&mut self, outcome: Result<(), RowError>) {
        self.records = self.records.saturating_add(1);
        if let Err(reason) = outcome {
            let skipped = self.skipped.entry(reason).or_insert(Skipped {
                count: 0,
                first_record: self.records,
            });
            skipped.count = skipped.count.saturating_add(1);
        }
    }
}

/// One line per reason, and nothing at all when every record was applied.
impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (reason, skipped) in &self.skipped {
            writeln!(
                f,
                "{}: skipped {} of {} records, first at data record {}: {reason}",
                reason.code(),
                skipped.count,
                self.records,
                skipped.first_record,
            )?;
        }
        Ok(())
    }
}
