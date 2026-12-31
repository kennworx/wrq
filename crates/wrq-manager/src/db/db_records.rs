//! Streams typed database records using the existing numeric time schema.
//! These codecs are independent of the client and runner wire formats.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;

pub(crate) trait Stored: Sized {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error>;
    fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error>;
}

pub(crate) fn serialize<T: Stored, S: Serializer>(value: &T, output: S) -> Result<S::Ok, S::Error> {
    value.serialize(output)
}

pub(crate) fn deserialize<'de, T: Stored, D: Deserializer<'de>>(input: D) -> Result<T, D::Error> {
    T::deserialize(input)
}

struct Borrowed<'a, T>(&'a T);

impl<T: Stored> Serialize for Borrowed<'_, T> {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        Stored::serialize(self.0, output)
    }
}

pub(crate) fn to_value<T: Stored>(record: &T) -> serde_json::Result<serde_json::Value> {
    serde_json::to_value(Borrowed(record))
}

pub(crate) fn from_value<T: Stored>(fields: serde_json::Value) -> serde_json::Result<T> {
    Ok(serde_json::from_value::<Owned<T>>(fields)?.0)
}

struct Owned<T>(T);

impl<'de, T: Stored> Deserialize<'de> for Owned<T> {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        T::deserialize(input).map(Self)
    }
}

pub(crate) mod optional {
    use super::{Borrowed, Deserialize, Deserializer, Owned, Serialize, Serializer, Stored};

    #[expect(clippy::ref_option, reason = "Serde passes the field by reference")]
    pub(crate) fn serialize<T: Stored, S: Serializer>(
        value: &Option<T>,
        output: S,
    ) -> Result<S::Ok, S::Error> {
        value.as_ref().map(Borrowed).serialize(output)
    }

    pub(crate) fn deserialize<'de, T: Stored, D: Deserializer<'de>>(
        input: D,
    ) -> Result<Option<T>, D::Error> {
        Ok(Option::<Owned<T>>::deserialize(input)?.map(|value| value.0))
    }
}

pub(crate) mod sequence {
    use super::{Borrowed, Deserialize, Deserializer, Owned, Serializer, Stored};

    pub(crate) fn serialize<T: Stored, S: Serializer>(
        values: &[T],
        output: S,
    ) -> Result<S::Ok, S::Error> {
        output.collect_seq(values.iter().map(Borrowed))
    }

    pub(crate) fn deserialize<'de, T: Stored, D: Deserializer<'de>>(
        input: D,
    ) -> Result<Vec<T>, D::Error> {
        Vec::<Owned<T>>::deserialize(input)
            .map(|values| values.into_iter().map(|value| value.0).collect())
    }
}

pub(crate) mod map {
    use super::{BTreeMap, Borrowed, Deserializer, Owned, Serializer, Stored};
    use serde::de::{MapAccess, Visitor};
    use std::{fmt, marker::PhantomData};

    pub(crate) fn serialize<T: Stored, S: Serializer>(
        values: &BTreeMap<String, T>,
        output: S,
    ) -> Result<S::Ok, S::Error> {
        output.collect_map(values.iter().map(|(key, value)| (key, Borrowed(value))))
    }

    pub(crate) fn deserialize<'de, T: Stored, D: Deserializer<'de>>(
        input: D,
    ) -> Result<BTreeMap<String, T>, D::Error> {
        struct RecordMap<T>(PhantomData<T>);

        impl<'de, T: Stored> Visitor<'de> for RecordMap<T> {
            type Value = BTreeMap<String, T>;

            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("a map of database records")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Self::Value, A::Error> {
                let mut values = BTreeMap::new();
                while let Some((key, Owned(value))) = input.next_entry()? {
                    values.insert(key, value);
                }
                Ok(values)
            }
        }
        input.deserialize_map(RecordMap(PhantomData))
    }
}

impl Stored for wrq_runner::AttemptEnd {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        wrq_runner::StoredAttemptEnd::serialize(self, output)
    }

    fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        wrq_runner::StoredAttemptEnd::deserialize(input)
    }
}
