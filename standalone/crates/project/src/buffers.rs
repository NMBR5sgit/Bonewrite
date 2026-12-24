//! Content-addressed little-endian buffers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::BufferRef;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dtype {
    /// Raw bytes (encoded images, schema 1.4).
    U8,
    U32,
    F32,
    F32x2,
    F32x3,
    F32x4,
}

impl Dtype {
    /// Bytes per element (an element of f32x3 is 3 floats).
    pub fn byte_size(self) -> u64 {
        match self {
            Dtype::U8 => 1,
            Dtype::U32 | Dtype::F32 => 4,
            Dtype::F32x2 => 8,
            Dtype::F32x3 => 12,
            Dtype::F32x4 => 16,
        }
    }
    /// Scalars per element.
    fn lanes(self) -> u64 {
        match self {
            Dtype::U8 => 1,
            _ => self.byte_size() / 4,
        }
    }
}

#[derive(Default)]
pub struct BufferStore {
    blobs: BTreeMap<String, Vec<u8>>,
}

impl BufferStore {
    fn put(&mut self, dtype: Dtype, bytes: Vec<u8>, scalars: u64) -> BufferRef {
        let hash = blake3::hash(&bytes).to_hex().to_string();
        self.blobs.entry(hash.clone()).or_insert(bytes);
        BufferRef { hash, dtype, count: scalars / dtype.lanes() }
    }
    pub fn put_f32(&mut self, dtype: Dtype, v: Vec<f32>) -> BufferRef {
        let n = v.len() as u64;
        let bytes = v.iter().flat_map(|f| f.to_le_bytes()).collect();
        self.put(dtype, bytes, n)
    }
    pub fn put_u32(&mut self, v: Vec<u32>) -> BufferRef {
        let n = v.len() as u64;
        let bytes = v.iter().flat_map(|f| f.to_le_bytes()).collect();
        self.put(Dtype::U32, bytes, n)
    }
    pub fn put_bytes(&mut self, v: Vec<u8>) -> BufferRef {
        let n = v.len() as u64;
        self.put(Dtype::U8, v, n)
    }
    /// Sorted by hash (deterministic entry order).
    pub fn blobs(&self) -> impl Iterator<Item = (&String, &Vec<u8>)> {
        self.blobs.iter()
    }
}

pub fn to_f32(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}
pub fn to_u32(b: &[u8]) -> Vec<u32> {
    b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect()
}
