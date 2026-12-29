pub fn has_quorum(voting_stake: u128, total_stake: u128) -> bool {
    let threshold = (total_stake / 3) * 2 + ((total_stake % 3) * 2) / 3;

    voting_stake <= total_stake && voting_stake > threshold
}

#[cfg(test)]
mod tests {
    use super::has_quorum;

    #[test]
    fn quorum_matches_strict_two_thirds_for_small_totals() {
        for total in 0..=100 {
            for votes in 0..=total + 1 {
                let expected = votes <= total && 3 * votes > 2 * total;
                assert_eq!(has_quorum(votes, total), expected, "{votes}/{total}");
            }
        }
    }

    #[test]
    fn quorum_at_maximum_stake_is_exact_without_overflow() {
        let total = u128::MAX;
        let third = total / 3;
        let boundary = total - third;
        assert!(!has_quorum(boundary, total));
        assert!(has_quorum(boundary + 1, total));
        assert!(has_quorum(boundary, total - 1));
        assert!(!has_quorum(total, total - 1));
    }
}
