//! Binary Merkle root over a list of 32-byte leaves.

use alloc::vec::Vec;

use crate::crypto::{Hash, tagged_hash};

/// Computes the Merkle root of `leaves`.
///
/// Interior nodes are hashed under their own domain tag so a leaf can never
/// be mistaken for a node. When a level has an odd number of entries the last
/// one is carried up unchanged instead of being paired with itself, which
/// avoids the classic duplicate-leaf ambiguity.
pub fn merkle_root(leaves: &[Hash]) -> Hash {
    if leaves.is_empty() {
        return tagged_hash("rust-proof/merkle-empty", &[]);
    }

    let mut level: Vec<Hash> = leaves.to_vec();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            match pair {
                [left, right] => next.push(tagged_hash("rust-proof/merkle-node", &[left, right])),
                [single] => next.push(*single),
                _ => unreachable!("chunks(2) yields one or two items"),
            }
        }
        level = next;
    }
    level[0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_depends_on_every_leaf_and_on_order() {
        let a = [1u8; 32];
        let b = [2u8; 32];
        let c = [3u8; 32];

        assert_ne!(merkle_root(&[]), merkle_root(&[a]));
        assert_eq!(merkle_root(&[a]), a);
        assert_ne!(merkle_root(&[a, b]), merkle_root(&[b, a]));
        assert_ne!(merkle_root(&[a, b, c]), merkle_root(&[a, b]));
        // The odd leaf is not duplicated.
        assert_ne!(merkle_root(&[a, b, c]), merkle_root(&[a, b, c, c]));
    }
}
