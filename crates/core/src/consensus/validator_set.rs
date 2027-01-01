use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::{
    crypto::{Hash, PublicKeyBytes, tagged_hash, verifying_key_from_bytes},
    state::Validator,
    traits::ToBytes,
};

pub struct ValidatorSet {
    validators: Vec<Validator>,
    total_stake: u128,
    root: Hash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ValidatorIndex(pub u32);

impl ToBytes for ValidatorIndex {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.0.write_bytes(out);
    }
}

pub enum ValidatorSetError {
    EmptySet,
    DuplicateValidators,
    ZeroStakeValidators,
    InvalidPublicKey,
    TooManyValidators,
    InvalidIndex,
}

impl ValidatorSet {
    pub fn new(mut validators: Vec<Validator>) -> Result<Self, ValidatorSetError> {
        if validators.is_empty() {
            return Err(ValidatorSetError::EmptySet);
        }

        if u32::try_from(validators.len() - 1).is_err() {
            return Err(ValidatorSetError::TooManyValidators);
        }

        validators.sort_unstable_by_key(|v| v.key);
        if validators.windows(2).any(|pair| pair[0].key == pair[1].key) {
            return Err(ValidatorSetError::DuplicateValidators);
        }
        if validators.iter().any(|v| v.stake == 0) {
            return Err(ValidatorSetError::ZeroStakeValidators);
        }
        if validators
            .iter()
            .any(|v| verifying_key_from_bytes(&v.key).is_err())
        {
            return Err(ValidatorSetError::InvalidPublicKey);
        }
        let total_stake: u128 = validators.iter().map(|v| v.stake as u128).sum();
        let mut bytes = Vec::with_capacity(8 + validators.len() * 41);
        (validators.len() as u64).write_bytes(&mut bytes);
        for validator in &validators {
            validator.write_bytes(&mut bytes);
        }
        let root = tagged_hash("borax/validator-set/v1", &[&bytes]);
        Ok(Self {
            validators,
            total_stake,
            root,
        })
    }

    pub fn total_stake(&self) -> u128 {
        self.total_stake
    }

    pub fn stake_of(&self, key: &PublicKeyBytes) -> Option<u64> {
        let index = self.index_of(key)?;
        Some(self.validator_at(index)?.stake)
    }

    pub fn root(&self) -> Hash {
        self.root
    }

    pub fn index_of(&self, key: &PublicKeyBytes) -> Option<ValidatorIndex> {
        self.validators
            .binary_search_by_key(key, |v| v.key)
            .ok()
            .and_then(|index| u32::try_from(index).ok())
            .map(ValidatorIndex)
    }

    pub fn validator_at(&self, index: ValidatorIndex) -> Option<&Validator> {
        self.validators.get(usize::try_from(index.0).ok()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Identity, SoftwareIdentity};
    use alloc::vec;

    fn validator(seed: u8, stake: u64) -> Validator {
        let identity = SoftwareIdentity::from_bytes(&[seed; 32]).unwrap();
        Validator {
            key: identity.public_key_bytes(),
            stake,
        }
    }

    #[test]
    fn indices_follow_key_order_and_reject_missing_entries() {
        let mut entries = [validator(1, 40), validator(2, 60)];
        entries.sort_unstable_by_key(|v| v.key);
        let set =
            ValidatorSet::new(vec![entries[1], entries[0]]).unwrap_or_else(|_| panic!("valid set"));
        for (index, entry) in [ValidatorIndex(0), ValidatorIndex(1)]
            .into_iter()
            .zip(&entries)
        {
            assert_eq!(set.index_of(&entry.key), Some(index));
            assert_eq!(set.validator_at(index), Some(entry));
        }
        assert_eq!(set.index_of(&validator(3, 10).key), None);
        assert_eq!(set.validator_at(ValidatorIndex(2)), None);
        assert_eq!(set.validator_at(ValidatorIndex(u32::MAX)), None);
    }

    #[test]
    fn index_encoding_is_four_bytes_big_endian() {
        assert_eq!(ValidatorIndex(0x0001_0203).to_bytes(), [0, 1, 2, 3]);
    }

    #[test]
    fn root_matches_protocol_fixture() {
        let key = crate::hex::decode_array(
            "036b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
        )
        .unwrap();
        let set = ValidatorSet::new(vec![Validator { key, stake: 100 }])
            .unwrap_or_else(|_| panic!("valid fixture"));
        assert_eq!(
            crate::hex::encode(&set.root()),
            "5355641e040490bd8bc9377ca8fc1b1deb81bd71cbe16d5467b62a3838e49f6e"
        );
    }

    #[test]
    fn root_binds_membership_and_weights_but_not_input_order() {
        let root = |a, b| {
            ValidatorSet::new(vec![a, b])
                .unwrap_or_else(|_| panic!("valid set"))
                .root()
        };
        let a = validator(1, 40);
        let b = validator(2, 60);
        assert_eq!(root(a, b), root(b, a));
        assert_ne!(root(a, b), root(a, validator(3, 60)));
        assert_ne!(root(a, b), root(validator(1, 60), validator(2, 40)));
    }

    #[test]
    fn unsorted_input_preserves_key_stake_pairs_and_wide_total() {
        let mut validators = vec![validator(1, u64::MAX), validator(2, 7), validator(3, 9)];
        validators.sort_unstable_by_key(|v| core::cmp::Reverse(v.key));
        let set = ValidatorSet::new(validators.clone()).unwrap_or_else(|_| panic!("valid set"));
        for v in validators {
            assert_eq!(set.stake_of(&v.key), Some(v.stake));
        }
        assert_eq!(set.stake_of(&validator(4, 1).key), None);
        assert_eq!(set.total_stake(), u128::from(u64::MAX) + 16);
    }

    #[test]
    fn rejects_duplicate_keys_even_with_different_stakes() {
        assert!(matches!(
            ValidatorSet::new(vec![validator(1, 2), validator(2, 3), validator(1, 4)]),
            Err(ValidatorSetError::DuplicateValidators)
        ));
    }

    #[test]
    fn rejects_empty_sets_zero_stake_and_invalid_keys() {
        assert!(matches!(
            ValidatorSet::new(vec![]),
            Err(ValidatorSetError::EmptySet)
        ));
        assert!(matches!(
            ValidatorSet::new(vec![validator(1, 1), validator(2, 0)]),
            Err(ValidatorSetError::ZeroStakeValidators)
        ));
        assert!(matches!(
            ValidatorSet::new(vec![Validator {
                key: [0; 33],
                stake: 1
            }]),
            Err(ValidatorSetError::InvalidPublicKey)
        ));
    }
}
