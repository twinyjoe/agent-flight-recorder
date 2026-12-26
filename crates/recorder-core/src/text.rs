use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A path or argument. Linux allows any bytes in these, but JSON text must be
/// Unicode, so other values are stored as `{"bytes": [...]}` instead of being
/// changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawText(pub OsString);

#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Text(String),
    Bytes { bytes: Vec<u8> },
}

impl<T: AsRef<OsStr>> From<T> for RawText {
    fn from(value: T) -> Self {
        Self(value.as_ref().to_owned())
    }
}

impl Serialize for RawText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Bytes<'a> {
            bytes: &'a [u8],
        }
        match self.0.to_str() {
            Some(text) => serializer.serialize_str(text),
            None => Bytes {
                bytes: self.0.as_bytes(),
            }
            .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for RawText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(match Stored::deserialize(deserializer)? {
            Stored::Text(text) => text.into(),
            Stored::Bytes { bytes } => OsString::from_vec(bytes),
        }))
    }
}
