//! Point-in-time engine observations, independent of the host transport.

/// An owned snapshot. Heights describe the local chain unless noted otherwise.
#[derive(Default, Copy, Clone, Debug)]
pub struct NodeStats {
    pub head_height: u64,
    pub finalized_height: u64,
    pub connected_peers: usize,
    pub known_peers: usize,
    pub pending_transactions: usize,
    /// Highest reported node peer height, excluding wallets. Not a trusted tip.
    pub sync_target: Option<u64>,
    /// Milliseconds since the first engine step, clamped on clock regression.
    pub uptime_ms: u64,
    pub node_counters: NodeCounters,
}
/// Saturating activity totals since startup, not counts of canonical blocks.
/// Successful local production also counts as an import.
#[derive(Default, Copy, Clone, Debug)]
pub struct NodeCounters {
    pub blocks_produced: u64,
    pub blocks_imported: u64,
    pub reorgs: u64,
    pub storage_errors: u64,
    pub transactions_accepted: u64,
    pub transactions_rejected: u64,
    pub transactions_included: u64,
}

impl NodeCounters {
    pub(crate) fn new() -> Self {
        NodeCounters::default()
    }
    pub(crate) fn record_block_produced(&mut self) {
        self.blocks_produced = self.blocks_produced.saturating_add(1);
    }

    pub(crate) fn record_block_imported(&mut self, transaction_count: usize) {
        self.blocks_imported = self.blocks_imported.saturating_add(1);
        self.transactions_included = self
            .transactions_included
            .saturating_add(transaction_count as u64);
    }

    pub(crate) fn record_reorg(&mut self) {
        self.reorgs = self.reorgs.saturating_add(1);
    }
    pub(crate) fn record_storage_error(&mut self) {
        self.storage_errors = self.storage_errors.saturating_add(1);
    }

    pub(crate) fn record_transaction_accepted(&mut self) {
        self.transactions_accepted = self.transactions_accepted.saturating_add(1);
    }

    pub(crate) fn record_transaction_rejected(&mut self) {
        self.transactions_rejected = self.transactions_rejected.saturating_add(1);
    }

    /// Total transaction submissions accepted or rejected since startup.
    pub fn transactions_received(&self) -> u64 {
        self.transactions_accepted
            .saturating_add(self.transactions_rejected)
    }
}

#[cfg(test)]
mod tests {
    use super::NodeCounters;

    #[test]
    fn received_counts_both_outcomes_without_overflow() {
        let mut counters = NodeCounters::new();
        counters.record_transaction_accepted();
        counters.record_transaction_rejected();
        assert_eq!(counters.transactions_received(), 2);

        counters.transactions_accepted = u64::MAX;
        counters.record_transaction_accepted();
        assert_eq!(counters.transactions_received(), u64::MAX);
    }
}
