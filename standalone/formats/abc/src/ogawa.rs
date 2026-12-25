//! Ogawa container reader (ADR-0063).
//!
//! An Ogawa file is a tree of *groups* and *data* blocks addressed by
//! absolute little-endian `u64` byte offsets. Layout, as defined by the
//! Alembic reference implementation (BSD-3; facts only, no code copied):
//!
//! * header, 16 bytes (`lib/Alembic/Ogawa/IStreams.cpp`,
//!   `IStreams::PrivateData::init`): the magic `Ogawa`, a frozen byte
//!   (`0xff` once the writer closed the file cleanly), a big-endian `u16`
//!   version (`1`), then the offset of the root group;
//! * group (`IGroup.cpp`, `IGroup::IGroup`): a `u64` child count followed
//!   by one `u64` per child. A child with the top bit set is data (offset
//!   in the low 63 bits, `EMPTY_DATA` = top bit only), otherwise a group
//!   (`EMPTY_GROUP` = 0). Constants: `Ogawa/Foundation.h`;
//! * data (`IData.cpp`, `IData::IData`): a `u64` byte size followed by the
//!   bytes.
//!
//! Everything is read from one in-memory buffer; every offset and size is
//! bounds-checked before use, so a malicious file yields [`Error::Corrupt`]
//! and never a panic or an oversized allocation (a child list can never be
//! longer than the file allows).

use std::fmt;

/// File magic (`IStreams.cpp`).
pub const MAGIC: &[u8; 5] = b"Ogawa";
/// HDF5 superblock signature (legacy Alembic files, `AbcCoreHDF5`).
pub const HDF5_MAGIC: &[u8; 8] = b"\x89HDF\r\n\x1a\n";
/// The only Ogawa container version (`IStreams.cpp`: `version == 1`).
pub const VERSION: u16 = 1;
const DATA_BIT: u64 = 1 << 63;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// No `Ogawa` magic.
    NotOgawa,
    /// The frozen byte is not `0xff`: the writer did not close the file.
    NotFrozen,
    /// Unknown container or archive version.
    Version(String),
    /// An offset, size or structure is out of bounds or malformed.
    Corrupt(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotOgawa => write!(f, "not an Ogawa file (no 'Ogawa' magic)"),
            Error::NotFrozen => write!(f, "the Ogawa file was not closed cleanly by its writer (frozen flag not set)"),
            Error::Version(v) => write!(f, "unsupported version: {v}"),
            Error::Corrupt(m) => write!(f, "corrupt Ogawa data: {m}"),
        }
    }
}

pub fn corrupt(m: impl Into<String>) -> Error {
    Error::Corrupt(m.into())
}

/// One entry of a group's child list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Child {
    /// Offset of a group (0 = empty group).
    Group(u64),
    /// Offset of a data block (0 = empty data).
    Data(u64),
}

impl Child {
    pub fn is_data(self) -> bool {
        matches!(self, Child::Data(_))
    }
    pub fn is_group(self) -> bool {
        matches!(self, Child::Group(_))
    }
}

/// Whether `head` starts like an HDF5 file (signature at offset 0, or at
/// the 512-byte multiples HDF5 allows for a user block, within `head`).
pub fn is_hdf5(head: &[u8]) -> bool {
    let mut at = 0usize;
    while at + HDF5_MAGIC.len() <= head.len() {
        if &head[at..at + HDF5_MAGIC.len()] == HDF5_MAGIC {
            return true;
        }
        at = if at == 0 { 512 } else { at * 2 };
    }
    false
}

#[derive(Debug, Clone, Copy)]
pub struct Ogawa<'a> {
    bytes: &'a [u8],
    /// Offset of the root group.
    pub root: u64,
}

impl<'a> Ogawa<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self, Error> {
        if bytes.len() < 5 || &bytes[..5] != MAGIC {
            return Err(Error::NotOgawa);
        }
        if bytes.len() < 16 {
            return Err(corrupt("the header is shorter than 16 bytes"));
        }
        if bytes[5] != 0xff {
            return Err(Error::NotFrozen);
        }
        let version = (u16::from(bytes[6]) << 8) | u16::from(bytes[7]);
        if version != VERSION {
            return Err(Error::Version(format!("Ogawa container version {version} (only {VERSION} exists)")));
        }
        let root = u64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes"));
        Ok(Self { bytes, root })
    }

    pub fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn u64_at(&self, pos: u64) -> Result<u64, Error> {
        let start = usize::try_from(pos).map_err(|_| corrupt(format!("offset {pos} is beyond the file")))?;
        let b = start.checked_add(8).and_then(|end| self.bytes.get(start..end)).ok_or_else(|| corrupt(format!("offset {pos} is beyond the file")))?;
        Ok(u64::from_le_bytes(b.try_into().expect("8 bytes")))
    }

    /// The children of the group at `pos` (empty for the empty group).
    pub fn children(&self, pos: u64) -> Result<Vec<Child>, Error> {
        if pos == 0 {
            return Ok(Vec::new());
        }
        let n = self.u64_at(pos)?;
        let first = pos + 8;
        let room = (self.len() - first.min(self.len())) / 8;
        if n > room {
            return Err(corrupt(format!("group at {pos} claims {n} children but the file has room for {room}")));
        }
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let v = self.u64_at(first + i * 8)?;
            if v & DATA_BIT != 0 {
                out.push(Child::Data(v & !DATA_BIT));
            } else {
                // Same sanity rule as IGroup::getGroup: a real group lies
                // past the header and is not its own child.
                if v != 0 && (v <= 8 || v == pos) {
                    return Err(corrupt(format!("group at {pos} has an invalid child group offset {v}")));
                }
                out.push(Child::Group(v));
            }
        }
        Ok(out)
    }

    /// The bytes of the data block at `pos` (empty for empty data).
    pub fn data(&self, pos: u64) -> Result<&'a [u8], Error> {
        if pos == 0 {
            return Ok(&[]);
        }
        let size = self.u64_at(pos)?;
        let start = pos + 8;
        let end = start
            .checked_add(size)
            .filter(|e| *e <= self.len())
            .ok_or_else(|| corrupt(format!("data at {pos} of {size} bytes runs past the end of the file")))?;
        Ok(&self.bytes[start as usize..end as usize])
    }
}
