//! Declarations of wire structs. Exported so that a
//! [`ClientDialect`](crate::dialect::ClientDialect) for another client version can declare its own
//! packages.

/// Declares structs whose fields are archived in declaration order.
#[macro_export]
macro_rules! archive_struct {
    ($($(#[$meta:meta])* pub struct $name:ident {
        $($(#[$field_meta:meta])* pub $field:ident: $ty:ty),* $(,)?
    })*) => {
        $(
            $(#[$meta])*
            #[derive(Clone, Debug, Default, PartialEq)]
            pub struct $name {
                $($(#[$field_meta])* pub $field: $ty,)*
            }

            impl $crate::wire::Archive for $name {
                #[allow(unused_variables)]
                fn put(&self, writer: &mut $crate::wire::ArchiveWriter) {
                    $($crate::wire::Archive::put(&self.$field, writer);)*
                }

                #[allow(unused_variables)]
                fn get(
                    reader: &mut $crate::wire::ArchiveReader<'_>,
                ) -> Result<Self, $crate::wire::WireError> {
                    Ok(Self {
                        $($field: $crate::wire::Archive::get(reader)?,)*
                    })
                }
            }

            impl $name {
                /// Fields declared by this struct itself.
                #[allow(dead_code)]
                pub const OWN_FIELDS: u16 = {
                    Self::OWN_FIELD_NAMES.len() as u16
                };
                #[allow(dead_code)]
                const OWN_FIELD_NAMES: &'static [&'static str] = &[$(stringify!($field)),*];
            }
        )*
    };
}

/// Declares baseline packages, given their object type and package number. Each `extends` another
/// struct, whose fields come first.
#[macro_export]
macro_rules! baseline_packages {
    ($(
        $(#[$meta:meta])*
        $name:ident($object_type:ident, $package_id:literal) extends $base:ident {
            $($(#[$field_meta:meta])* $field:ident: $ty:ty),* $(,)?
        }
    )*) => {
        $(
            $crate::archive_struct! {
                $(#[$meta])*
                pub struct $name {
                    pub base: $base,
                    $($(#[$field_meta])* pub $field: $ty,)*
                }
            }

            impl $crate::wire::Package for $name {
                const NAME: &'static str = stringify!($name);
                const OBJECT_TYPE: $crate::wire::ObjectType =
                    $crate::wire::ObjectType::$object_type;
                const PACKAGE_ID: u8 = $package_id;
                const FIELD_COUNT: u16 = Self::SYNCED_FIELDS;
            }

            impl $name {
                /// Synchronized fields, including inherited ones.
                pub const SYNCED_FIELDS: u16 = $base::SYNCED_FIELDS + Self::OWN_FIELDS - 1;

                /// Index of a field that the package declares itself, for deltas.
                pub fn index_of(field: &str) -> Option<u16> {
                    let mut names = Self::OWN_FIELD_NAMES.iter().skip(1);
                    let own = names.position(|name| *name == field)?;
                    Some($base::SYNCED_FIELDS + own as u16)
                }
            }
        )*
    };
}

/// Gives [`archive_struct!`] types their message names.
macro_rules! game_messages {
    ($($name:ident = $text:literal),* $(,)?) => {
        $(impl $crate::wire::GameWire for $name {
            const NAME: &'static str = $text;
            const MEMBERS: u16 = Self::OWN_FIELDS;
        })*
    };
}
