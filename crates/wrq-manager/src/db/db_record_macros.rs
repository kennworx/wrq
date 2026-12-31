//! Declares wire and storage Serde attributes on one list of typed record fields.
//! Storage derives use Serde's remote format to avoid copying the domain record.

macro_rules! stored_record {
    ({$(#[$type_attr:meta])*} $vis:vis struct $type:ident as $record:ident : $remote:literal {
        $($(#[$attr:meta])* $(@[$wire:meta])? $(~[$disk:meta])? $field_vis:vis $field:ident: $ty:ty,)*
    }) => {
        $(#[$type_attr])*
        #[derive(serde::Serialize, serde::Deserialize)]
        $vis struct $type {
            $($(#[$attr])* $(#[$wire])? $field_vis $field: $ty,)*
        }

        #[derive(serde::Serialize, serde::Deserialize)]
        #[serde(remote = $remote)]
        struct $record {
            $($(#[$attr])* $(#[$disk])? $field: $ty,)*
        }

        impl crate::db_records::Stored for $type {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                $record::serialize(self, serializer)
            }

            fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                $record::deserialize(deserializer)
            }
        }
    };
}
