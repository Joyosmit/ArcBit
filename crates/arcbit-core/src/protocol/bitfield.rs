//! Compact bit-packed Bitfield per BEP-0003 (MSB-first within each byte).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bitfield {
    bytes: Vec<u8>,
    num_pieces: usize,
    ones: usize,
}

impl Bitfield {
    pub fn empty(num_pieces: usize) -> Self {
        let byte_len = num_pieces.div_ceil(8);
        Self {
            bytes: vec![0u8; byte_len],
            num_pieces,
            ones: 0,
        }
    }

    pub fn full(num_pieces: usize) -> Self {
        let mut bf = Self::empty(num_pieces);
        for i in 0..num_pieces {
            bf.set(i);
        }
        bf
    }

    /// Construct from wire bytes, masking any spare trailing bits to zero per BEP-0003.
    pub fn from_wire(mut bytes: Vec<u8>, num_pieces: usize) -> Option<Self> {
        let expected_len = num_pieces.div_ceil(8);
        if bytes.len() != expected_len {
            return None;
        }
        let rem = num_pieces % 8;
        if rem != 0 {
            if let Some(last) = bytes.last_mut() {
                let mask = !((1u8 << (8 - rem)) - 1);
                *last &= mask;
            }
        }
        let ones: usize = bytes.iter().map(|b| b.count_ones() as usize).sum();
        Some(Self {
            bytes,
            num_pieces,
            ones,
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn len(&self) -> usize {
        self.num_pieces
    }

    pub fn is_empty(&self) -> bool {
        self.num_pieces == 0
    }

    pub fn count_ones(&self) -> usize {
        self.ones
    }

    pub fn is_complete(&self) -> bool {
        self.num_pieces > 0 && self.ones == self.num_pieces
    }

    pub fn has(&self, index: usize) -> bool {
        if index >= self.num_pieces {
            return false;
        }
        let byte = self.bytes[index / 8];
        let bit = 7 - (index % 8);
        (byte & (1 << bit)) != 0
    }

    /// Set piece bit; returns `true` if the bit transitioned from 0 -> 1.
    pub fn set(&mut self, index: usize) -> bool {
        if index >= self.num_pieces {
            return false;
        }
        let bit = 7 - (index % 8);
        let mask = 1u8 << bit;
        let b = &mut self.bytes[index / 8];
        if (*b & mask) == 0 {
            *b |= mask;
            self.ones += 1;
            true
        } else {
            false
        }
    }

    /// Clear piece bit; returns `true` if the bit transitioned from 1 -> 0.
    pub fn clear(&mut self, index: usize) -> bool {
        if index >= self.num_pieces {
            return false;
        }
        let bit = 7 - (index % 8);
        let mask = 1u8 << bit;
        let b = &mut self.bytes[index / 8];
        if (*b & mask) != 0 {
            *b &= !mask;
            self.ones -= 1;
            true
        } else {
            false
        }
    }

    /// Returns true if `other` has at least one piece that `self` does not have.
    pub fn needs_from(&self, other: &Bitfield) -> bool {
        self.bytes
            .iter()
            .zip(other.bytes.iter())
            .any(|(&mine, &theirs)| (theirs & !mine) != 0)
    }

    pub fn iter_set_indices(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.num_pieces).filter(|&i| self.has(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitfield_set_clear_and_spare_masking() {
        let mut bf = Bitfield::empty(10);
        assert!(bf.set(0));
        assert!(!bf.set(0));
        assert!(bf.set(9));
        assert!(bf.has(0));
        assert!(bf.has(9));
        assert!(!bf.has(5));
        assert_eq!(bf.count_ones(), 2);

        // Wire bytes with dirty spare bits in the last 6 bits
        let parsed = Bitfield::from_wire(vec![0xFF, 0xFF], 10).unwrap();
        assert_eq!(parsed.count_ones(), 10);
        assert!(parsed.is_complete());
        assert_eq!(parsed.as_bytes(), &[0xFF, 0xC0]);
    }
}
