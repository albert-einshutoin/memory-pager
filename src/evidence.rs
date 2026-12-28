//! Evidence refs: pointers from Memory Pager records into original bytes held
//! in a QZT container, and their verification through qzt's verified reads.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// A pointer to an exact byte range of original evidence inside a `.qzt` file.
///
/// `offset` is the logical (uncompressed) byte offset in the container, which
/// is what [`qzt::QztFileReader::read_range_verified`] takes. `doc_id` names
/// the QZT Document Index entry that must contain the range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceRef {
    /// Hex of the 128-bit QZT container id.
    #[serde(with = "hex16")]
    pub container_id: [u8; 16],
    /// Document id in the QZT Document Index.
    pub doc_id: String,
    /// Logical byte offset of the range in the container.
    pub offset: u64,
    /// Exact length of the range in bytes.
    pub length: u64,
    /// BLAKE3 of the exact original bytes of the range.
    #[serde(with = "hex32")]
    pub blake3: [u8; 32],
}

impl EvidenceRef {
    /// The checksum in the form qzt's verified reads expect.
    pub fn checksum(&self) -> qzt::Checksum {
        checksum_from(self.blake3)
    }

    /// End offset (exclusive), or `None` on overflow.
    pub fn end(&self) -> Option<u64> {
        self.offset.checked_add(self.length)
    }

    /// Short human-readable label, e.g. `notes/a.txt@120+88#1f2e3d4c`.
    pub fn label(&self) -> String {
        format!(
            "{}@{}+{}#{}",
            self.doc_id,
            self.offset,
            self.length,
            &to_hex(&self.blake3)[..8]
        )
    }
}

/// Builds a BLAKE3 [`qzt::Checksum`] from a raw digest.
pub fn checksum_from(value: [u8; 32]) -> qzt::Checksum {
    qzt::Checksum {
        algorithm: "blake3".to_owned(),
        value,
    }
}

/// BLAKE3 digest of `bytes`, computed through qzt so both sides agree.
pub fn blake3(bytes: &[u8]) -> [u8; 32] {
    qzt::Checksum::blake3(bytes).value
}

/// Lowercase hex encoding.
pub fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 15)]));
    }
    out
}

/// Decodes lowercase or uppercase hex into exactly `N` bytes.
pub fn from_hex<const N: usize>(text: &str) -> Result<[u8; N]> {
    let invalid = || Error::InvalidHex(text.to_owned());
    if text.len() != N * 2 || !text.is_ascii() {
        return Err(invalid());
    }
    let mut out = [0_u8; N];
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
        *slot = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
    }
    Ok(out)
}

macro_rules! hex_serde {
    ($name:ident, $len:literal) => {
        pub(crate) mod $name {
            use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

            pub fn serialize<S: Serializer>(value: &[u8; $len], s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&super::to_hex(value))
            }

            pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; $len], D::Error> {
                let text = String::deserialize(d)?;
                super::from_hex::<$len>(&text).map_err(D::Error::custom)
            }
        }
    };
}

hex_serde!(hex16, 16);
hex_serde!(hex32, 32);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        let bytes = [0x00, 0x7f, 0xab, 0xff];
        assert_eq!(to_hex(&bytes), "007fabff");
        assert_eq!(from_hex::<4>("007fabff").unwrap(), bytes);
        assert_eq!(from_hex::<4>("007FABFF").unwrap(), bytes);
    }

    #[test]
    fn hex_rejects_bad_input() {
        assert!(from_hex::<2>("abc").is_err());
        assert!(from_hex::<2>("zzzz").is_err());
        assert!(from_hex::<2>("ééé").is_err());
    }

    #[test]
    fn ref_serializes_digests_as_hex() {
        let evidence = EvidenceRef {
            container_id: [1; 16],
            doc_id: "a.txt".into(),
            offset: 3,
            length: 4,
            blake3: blake3(b"abcd"),
        };
        let json = serde_json::to_string(&evidence).unwrap();
        assert!(json.contains(&"01".repeat(16)));
        let back: EvidenceRef = serde_json::from_str(&json).unwrap();
        assert_eq!(back, evidence);
        assert_eq!(back.checksum(), qzt::Checksum::blake3(b"abcd"));
    }
}
