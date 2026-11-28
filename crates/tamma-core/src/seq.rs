//! Monotonic committed sequence numbers.
//!
//! SQLite stores sequence numbers as positive signed 64-bit integers, so the valid range is
//! `0..=i64::MAX` (`0` meaning "before genesis"). On the wire a [`Seq`] is always a *decimal
//! string* so JavaScript clients never lose precision above 2^53; deserialization also accepts
//! a bare JSON integer for convenience.

use std::fmt;
use std::str::FromStr;

use serde::{de, Deserialize, Deserializer, Serialize, Serializer};

use crate::error::CoreError;

/// A committed event sequence number (or a cursor pointing *after* one).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Seq(u64);

impl Seq {
    /// The cursor before the first event.
    pub const ZERO: Seq = Seq(0);
    /// Largest value SQLite can represent.
    pub const MAX: Seq = Seq(i64::MAX as u64);

    /// Builds a sequence number, rejecting values SQLite cannot store.
    pub fn new(value: u64) -> Result<Self, CoreError> {
        if value > Self::MAX.0 {
            return Err(CoreError::InvalidSeq(value.to_string()));
        }
        Ok(Seq(value))
    }

    /// Converts a value read from SQLite. Negative values are corrupt rows.
    pub fn from_sql(value: i64) -> Result<Self, CoreError> {
        u64::try_from(value)
            .map(Seq)
            .map_err(|_| CoreError::InvalidSeq(value.to_string()))
    }

    pub fn get(self) -> u64 {
        self.0
    }

    /// Value suitable for binding into SQLite.
    pub fn as_sql(self) -> i64 {
        // Invariant: constructors cap the value at i64::MAX.
        self.0 as i64
    }
}

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for Seq {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(CoreError::InvalidSeq(s.to_owned()));
        }
        let value: u64 = s.parse().map_err(|_| CoreError::InvalidSeq(s.to_owned()))?;
        Seq::new(value)
    }
}

impl Serialize for Seq {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Seq {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = Seq;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a non-negative decimal sequence number string")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Seq, E> {
                v.parse().map_err(E::custom)
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Seq, E> {
                Seq::new(v).map_err(E::custom)
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Seq, E> {
                Seq::from_sql(v).map_err(E::custom)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_as_decimal_string() {
        let seq = Seq::new(9_007_199_254_740_993).unwrap();
        assert_eq!(serde_json::to_string(&seq).unwrap(), "\"9007199254740993\"");
    }

    #[test]
    fn deserializes_strings_and_integers() {
        assert_eq!(serde_json::from_str::<Seq>("\"42\"").unwrap().get(), 42);
        assert_eq!(serde_json::from_str::<Seq>("42").unwrap().get(), 42);
    }

    #[test]
    fn rejects_out_of_range_and_garbage() {
        assert!(Seq::new(u64::MAX).is_err());
        assert!(serde_json::from_str::<Seq>("\"-1\"").is_err());
        assert!(serde_json::from_str::<Seq>("\"1e3\"").is_err());
        assert!(serde_json::from_str::<Seq>("\"\"").is_err());
        assert!(serde_json::from_str::<Seq>("-5").is_err());
        assert!(Seq::from_sql(-1).is_err());
    }
}
