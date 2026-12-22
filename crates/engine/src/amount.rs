//! Amounts of money as they appear in a transaction.

use std::str::FromStr;

use rust_decimal::Decimal;

use crate::Rejection;

/// Decimal places that amounts and balances may use.
const DECIMAL_PLACES: u32 = 4;

/// The largest amount or balance: every bit of the decimal's 96-bit integer set,
/// at four decimal places. Above this `Decimal` drops decimal places and rounds
/// instead of failing, so staying below it is what keeps sums exact.
pub(crate) const MAX: Decimal =
    Decimal::from_parts(u32::MAX, u32::MAX, u32::MAX, false, DECIMAL_PLACES);

/// The longest valid amount has 30 characters. The rest is room for padding.
const MAX_TEXT_LENGTH: usize = 64;

/// A positive amount with at most four decimal places.
///
/// Parsing is the only way to make one, so the engine never has to check again.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub struct Amount(Decimal);

impl Amount {
    pub(crate) const fn value(self) -> Decimal {
        self.0
    }
}

impl FromStr for Amount {
    type Err = Rejection;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // `Decimal` recurses once per leading zero in unoptimized builds, so very
        // long text would overflow the stack. It also allows `1_000`, which is
        // Rust notation and not a bank's.
        if text.len() > MAX_TEXT_LENGTH || text.contains('_') {
            return Err(Rejection::InvalidAmount);
        }
        // Trailing zeros carry no precision: 1.50000 is a valid 1.5.
        let value = Decimal::from_str_exact(text)
            .map_err(|_| Rejection::InvalidAmount)?
            .normalize();
        if value > Decimal::ZERO && value <= MAX && value.scale() <= DECIMAL_PLACES {
            Ok(Self(value))
        } else {
            Err(Rejection::InvalidAmount)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_positive_amounts_with_up_to_four_places() {
        for (text, expected) in [
            ("1", "1"),
            ("1.", "1"),
            (".5", "0.5"),
            ("+1", "1"),
            ("001.10", "1.1"),
            ("0.0001", "0.0001"),
            ("1.50000", "1.5"),
            (
                "7922816251426433759354395.0335",
                "7922816251426433759354395.0335",
            ),
        ] {
            let amount: Amount = text.parse().expect(text);
            assert_eq!(amount.value().to_string(), expected, "{text}");
        }
    }

    #[test]
    fn rejects_long_text_without_exhausting_the_stack() {
        let text = "0".repeat(1_000_000) + "1";
        assert_eq!(text.parse::<Amount>(), Err(Rejection::InvalidAmount));
    }

    #[test]
    fn rejects_everything_else() {
        for text in [
            "",
            " ",
            ".",
            "0",
            "0.0000",
            "-1",
            "1.00001",
            "1e3",
            "1_000",
            "1,5",
            "0x10",
            "NaN",
            "inf",
            "7922816251426433759354395.0336",
            "79228162514264337593543950335",
            "123456789012345678901234567890",
        ] {
            assert_eq!(
                text.parse::<Amount>(),
                Err(Rejection::InvalidAmount),
                "{text:?}"
            );
        }
    }
}
