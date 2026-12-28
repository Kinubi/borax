//! The node's list of other nodes and where to reach them.
//!
//! The list holds one signed [`PeerRecord`] per node. It is filled from the
//! answers to `Request::Peers` and read from when answering that request or
//! looking for someone to connect to.
//!
//! Records cost nothing to make, so the list defends itself. It has a fixed
//! capacity. A single peer may only have supplied a share of it. When it is
//! full, a record is only admitted if it came from the node it describes,
//! over a connection on which that node proved its key; it then replaces
//! the entry that has failed the most dial attempts.
//!
//! A node only passes on the records of nodes it is connected to at that
//! moment. A record for a node that has gone away therefore stops
//! circulating once its last peer notices, instead of being handed back and
//! forth between nodes that each forgot it and learned it again.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::ops::Bound;

use crate::chain::Chain;
use crate::store::StoreError;

use borax_core::crypto::{Identity, PeerId};
use borax_network::discovery::{
    MAX_ADDRESSES_PER_RECORD, MAX_RECORDS_PER_RESPONSE, PeerAddress, PeerRecord,
};

/// A node that could not be reached this many times in a row is forgotten.
const MAX_DIAL_FAILURES: u8 = 4;
/// Most nodes dialled in one pass.
const DIALS_PER_PASS: usize = 2;
/// The wait before a node is dialled again doubles with each failure, up
/// to this many doublings.
const MAX_BACKOFF_DOUBLINGS: u8 = 6;
/// Room allowed per record when sizing a response, on top of its addresses.
const RECORD_OVERHEAD: usize = 160;

struct Entry {
    record: PeerRecord,
    /// The peer the record was received from.
    source: PeerId,
    /// Dial attempts since the node was last connected.
    failures: u8,
    /// Earliest time for the next dial attempt.
    next_attempt_ms: u64,
}

pub(crate) struct AddressBook {
    local_peer: PeerId,
    capacity: usize,
    entries: BTreeMap<PeerId, Entry>,
    dirty: bool,
    blocked: BTreeSet<PeerId>,
    local_addresses: Vec<PeerAddress>,
    local_record: Option<PeerRecord>,
    local_changed: bool,
    /// Where the last response or dial pass stopped, so that successive
    /// ones cover the whole list.
    cursor: Option<PeerId>,
}

impl AddressBook {
    pub(crate) fn new(local_peer: PeerId, capacity: usize) -> Self {
        Self {
            local_peer,
            capacity,
            entries: BTreeMap::new(),
            dirty: false,
            blocked: BTreeSet::new(),
            local_addresses: Vec::new(),
            local_record: None,
            local_changed: false,
            cursor: None,
        }
    }

    /// Replay through normal admission, including signature and source checks.
    /// Dial timers and failure counts are local to this run.
    pub(crate) fn restore(&mut self, chain: &Chain) -> Result<(), StoreError> {
        let Some(bytes) = chain.peer_cache()? else {
            return Ok(());
        };
        let mut remaining = bytes.as_slice();
        while self.entries.len() < self.capacity && !remaining.is_empty() {
            let Ok(((source, record), rest)) =
                postcard::take_from_bytes::<(PeerId, PeerRecord)>(remaining)
            else {
                // A damaged discovery cache should not prevent startup.
                log::warn!("ignoring undecodable peer cache suffix");
                break;
            };
            self.insert(source, record, |_| false);
            remaining = rest;
        }
        self.dirty = false;
        Ok(())
    }

    pub(crate) fn persist(&mut self, chain: &mut Chain) -> Result<(), StoreError> {
        if !self.dirty {
            return Ok(());
        }
        let mut bytes = Vec::new();
        for entry in self.entries.values() {
            bytes.extend(
                postcard::to_allocvec(&(entry.source, &entry.record))
                    .map_err(|_| StoreError::Corrupt)?,
            );
        }
        chain.save_peer_cache(&bytes)?;
        self.dirty = false;
        Ok(())
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, peer: &PeerId) -> bool {
        self.entries.contains_key(peer)
    }

    /// Notes an address the local node can be reached at.
    pub(crate) fn add_local_address(&mut self, address: PeerAddress) {
        if self.local_addresses.len() < MAX_ADDRESSES_PER_RECORD
            && !self.local_addresses.contains(&address)
        {
            self.local_addresses.push(address);
            self.local_changed = true;
        }
    }

    /// The local node's own record, signed again if its addresses changed.
    fn local_record(&mut self, now_ms: u64, identity: &dyn Identity) -> Option<&PeerRecord> {
        if self.local_changed {
            let sequence = self
                .local_record
                .as_ref()
                .map_or(now_ms, |record| now_ms.max(record.sequence + 1));
            match PeerRecord::sign(identity, sequence, self.local_addresses.clone()) {
                Ok(record) => {
                    self.local_record = Some(record);
                    self.local_changed = false;
                }
                Err(_) => log::warn!("could not sign the node's address record"),
            }
        }
        self.local_record.as_ref()
    }

    /// Considers a record received from `source`. Returns whether the list
    /// changed.
    pub(crate) fn insert(
        &mut self,
        source: PeerId,
        record: PeerRecord,
        is_connected: impl Fn(&PeerId) -> bool,
    ) -> bool {
        let peer = record.peer_id();
        if peer == self.local_peer || self.blocked.contains(&peer) {
            return false;
        }
        // Everything cheap is checked before the signature.
        let known = self.entries.get(&peer);
        if known.is_some_and(|entry| entry.record.sequence >= record.sequence) {
            return false;
        }
        let first_hand = source == peer;
        if known.is_none() {
            let from_source = self
                .entries
                .values()
                .filter(|entry| entry.source == source)
                .count();
            if !first_hand && from_source >= self.capacity.div_ceil(4) {
                return false;
            }
            if self.entries.len() >= self.capacity && !first_hand {
                return false;
            }
        }
        if record.verify().is_err() {
            return false;
        }

        // A newer record without addresses means the node no longer
        // accepts connections.
        if record.addresses.is_empty() {
            let removed = self.entries.remove(&peer).is_some();
            self.dirty |= removed;
            return removed;
        }

        if known.is_none() && self.entries.len() >= self.capacity {
            let evict = self
                .entries
                .iter()
                .filter(|(peer, _)| !is_connected(peer))
                .max_by_key(|(_, entry)| entry.failures)
                .map(|(peer, _)| *peer);
            match evict {
                Some(evict) => self.entries.remove(&evict),
                None => return false,
            };
        }

        self.dirty = true;
        self.entries.insert(
            peer,
            Entry {
                record,
                source,
                failures: 0,
                next_attempt_ms: 0,
            },
        );
        true
    }

    /// The peer completed a handshake.
    pub(crate) fn on_connected(&mut self, peer: &PeerId) {
        if let Some(entry) = self.entries.get_mut(peer) {
            entry.failures = 0;
        }
    }

    /// The connection to the peer ended. It is not dialled again before
    /// `retry_ms`.
    pub(crate) fn on_disconnected(&mut self, peer: &PeerId, retry_ms: u64) {
        if let Some(entry) = self.entries.get_mut(peer) {
            entry.next_attempt_ms = retry_ms;
        }
    }

    /// Forgets a peer that broke the rules and refuses to learn it again.
    pub(crate) fn block(&mut self, peer: PeerId) {
        self.dirty |= self.entries.remove(&peer).is_some();
        self.blocked.insert(peer);
    }

    pub(crate) fn unblock(&mut self, peer: &PeerId) {
        self.blocked.remove(peer);
    }

    /// Keys of the list in order, starting after the cursor and wrapping
    /// round.
    fn rotation(&self) -> impl Iterator<Item = (&PeerId, &Entry)> {
        let split = self.cursor.unwrap_or([0xff; 32]);
        self.entries
            .range((Bound::Excluded(split), Bound::Unbounded))
            .chain(self.entries.range(..=split))
    }

    /// Records to send to `requester`: the local node's own, then those of
    /// the nodes it is connected to, within `max_bytes`.
    pub(crate) fn records_for(
        &mut self,
        now_ms: u64,
        identity: &dyn Identity,
        requester: &PeerId,
        max_bytes: usize,
        is_connected: impl Fn(&PeerId) -> bool,
    ) -> Vec<PeerRecord> {
        let size = |record: &PeerRecord| {
            RECORD_OVERHEAD
                + record
                    .addresses
                    .iter()
                    .map(|address| address.transport.len() + address.address.len() + 4)
                    .sum::<usize>()
        };

        let mut records = Vec::new();
        let mut budget = max_bytes;
        if let Some(record) = self.local_record(now_ms, identity)
            && size(record) <= budget
        {
            budget -= size(record);
            records.push(record.clone());
        }

        let mut last = None;
        for (peer, entry) in self.rotation() {
            if records.len() >= MAX_RECORDS_PER_RESPONSE {
                break;
            }
            if peer == requester || !is_connected(peer) || size(&entry.record) > budget {
                continue;
            }
            budget -= size(&entry.record);
            records.push(entry.record.clone());
            last = Some(*peer);
        }
        if last.is_some() {
            self.cursor = last;
        }
        records
    }

    /// Picks up to `wanted` nodes to dial and returns their addresses.
    /// `interval_ms` is the base wait between attempts at the same node.
    pub(crate) fn dial_candidates(
        &mut self,
        now_ms: u64,
        interval_ms: u64,
        wanted: usize,
        is_connected: impl Fn(&PeerId) -> bool,
    ) -> Vec<PeerAddress> {
        let due: Vec<PeerId> = self
            .rotation()
            .filter(|(peer, entry)| entry.next_attempt_ms <= now_ms && !is_connected(peer))
            .map(|(peer, _)| *peer)
            .take(wanted.min(DIALS_PER_PASS))
            .collect();

        let mut addresses = Vec::new();
        for peer in due {
            self.cursor = Some(peer);
            let Some(entry) = self.entries.get_mut(&peer) else {
                continue;
            };
            // Still not connected after the last attempts: give up on it.
            if entry.failures >= MAX_DIAL_FAILURES {
                self.entries.remove(&peer);
                self.dirty = true;
                continue;
            }
            let wait = interval_ms.saturating_mul(1 << entry.failures.min(MAX_BACKOFF_DOUBLINGS));
            entry.failures += 1;
            entry.next_attempt_ms = now_ms.saturating_add(wait);
            addresses.extend(entry.record.addresses.iter().cloned());
        }
        addresses
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::vec;
    use borax_core::crypto::SoftwareIdentity;
    use borax_network::discovery::TRANSPORT_LIBP2P;

    fn identity(seed: u8) -> SoftwareIdentity {
        SoftwareIdentity::from_bytes(&[seed; 32]).unwrap()
    }

    fn record(seed: u8, sequence: u64) -> PeerRecord {
        let address = PeerAddress::new(TRANSPORT_LIBP2P, format!("/ip4/10.0.0.{seed}/tcp/4001"));
        PeerRecord::sign(&identity(seed), sequence, vec![address]).unwrap()
    }

    fn peer(seed: u8) -> PeerId {
        identity(seed).peer_id()
    }

    fn book(capacity: usize) -> AddressBook {
        AddressBook::new(peer(1), capacity)
    }

    const NOBODY: fn(&PeerId) -> bool = |_| false;
    const EVERYBODY: fn(&PeerId) -> bool = |_| true;

    fn test_chain() -> Chain {
        Chain::open(
            &borax_core::genesis::Genesis::development(),
            alloc::boxed::Box::new(crate::store::MemoryStore::new()),
            crate::chain::ChainConfig {
                snapshot_interval: 10,
                block_retention: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn rejected_records_do_not_consume_restore_capacity() {
        let mut chain = test_chain();
        let mut bytes = Vec::new();
        for (source, seed) in [(2, 3), (2, 4), (5, 5)] {
            bytes.extend(postcard::to_allocvec(&(peer(source), record(seed, 1))).unwrap());
        }
        chain.save_peer_cache(&bytes).unwrap();
        let mut restored = book(2);
        restored.restore(&chain).unwrap();
        assert!(restored.contains(&peer(3)));
        assert!(!restored.contains(&peer(4)));
        assert!(restored.contains(&peer(5)));
    }

    #[test]
    fn cache_rechecks_signatures_and_respects_reduced_capacity() {
        let mut chain = test_chain();
        let mut original = book(4);
        for seed in 2..=4 {
            original.insert(peer(seed), record(seed, 10), NOBODY);
        }
        original.entries.get_mut(&peer(2)).unwrap().record.sequence += 1;
        original.persist(&mut chain).unwrap();
        let mut restored = book(4);
        restored.restore(&chain).unwrap();
        assert_eq!(restored.len(), 2);
        assert!(!restored.contains(&peer(2)));
        original.block(peer(2));
        original.persist(&mut chain).unwrap();
        let mut smaller = book(1);
        smaller.restore(&chain).unwrap();
        assert_eq!(smaller.len(), 1);
    }

    #[test]
    fn cache_restores_sources_and_tracks_only_record_changes() {
        let mut chain = test_chain();
        let mut original = book(4);
        original.insert(peer(2), record(3, 10), NOBODY);
        original.persist(&mut chain).unwrap();
        let mut restored = book(4);
        restored.restore(&chain).unwrap();
        assert!(!restored.insert(peer(2), record(4, 10), NOBODY));
        assert_eq!(
            restored.dial_candidates(0, 1, 1, NOBODY),
            record(3, 10).addresses
        );
        assert!(!restored.dirty);
        restored.block(peer(3));
        restored.persist(&mut chain).unwrap();
        let mut empty = book(4);
        empty.restore(&chain).unwrap();
        assert_eq!(empty.len(), 0);
        restored.unblock(&peer(3));
        assert!(restored.insert(peer(2), record(3, 10), NOBODY));
    }

    #[test]
    fn newer_records_replace_older_ones() {
        let mut book = book(8);
        assert!(book.insert(peer(2), record(3, 10), NOBODY));
        assert!(!book.insert(peer(2), record(3, 10), NOBODY));
        assert!(!book.insert(peer(2), record(3, 9), NOBODY));
        assert!(book.insert(peer(2), record(3, 11), NOBODY));
        assert_eq!(book.len(), 1);
    }

    #[test]
    fn own_forged_and_blocked_records_are_refused() {
        let mut book = book(8);
        assert!(!book.insert(peer(2), record(1, 10), NOBODY));

        let mut forged = record(3, 10);
        forged.addresses[0].address = "/ip4/10.9.9.9/tcp/1".into();
        assert!(!book.insert(peer(2), forged, NOBODY));

        book.block(peer(4));
        assert!(!book.insert(peer(2), record(4, 10), NOBODY));
        assert_eq!(book.len(), 0);
    }

    #[test]
    fn an_empty_newer_record_removes_the_node() {
        let mut book = book(8);
        book.insert(peer(2), record(3, 10), NOBODY);
        let empty = PeerRecord::sign(&identity(3), 11, Vec::new()).unwrap();
        assert!(book.insert(peer(2), empty, NOBODY));
        assert_eq!(book.len(), 0);
    }

    #[test]
    fn one_source_cannot_fill_the_list() {
        let mut book = book(8);
        for seed in 10..20 {
            book.insert(peer(2), record(seed, 1), NOBODY);
        }
        assert_eq!(book.len(), 2);
    }

    #[test]
    fn a_full_list_only_admits_first_hand_records() {
        let mut book = book(4);
        for seed in 10..14 {
            // Each from a different source.
            assert!(book.insert(peer(seed + 100), record(seed, 1), NOBODY));
        }
        assert!(!book.insert(peer(99), record(20, 1), NOBODY));
        assert!(book.insert(peer(21), record(21, 1), NOBODY));
        assert_eq!(book.len(), 4);
        assert!(book.contains(&peer(21)));
    }

    #[test]
    fn unreachable_nodes_back_off_and_are_then_forgotten() {
        let mut book = book(8);
        book.insert(peer(2), record(3, 1), NOBODY);

        let mut now = 0;
        let mut attempts = 0;
        while book.len() == 1 {
            if !book.dial_candidates(now, 1_000, 8, NOBODY).is_empty() {
                attempts += 1;
                // Not due again straight away.
                assert!(book.dial_candidates(now, 1_000, 8, NOBODY).is_empty());
            }
            now += 1_000;
        }
        assert_eq!(attempts, MAX_DIAL_FAILURES);
    }

    #[test]
    fn connecting_clears_the_failure_count() {
        let mut book = book(8);
        book.insert(peer(2), record(3, 1), NOBODY);
        for round in 0..20u64 {
            let now = round * 100_000;
            assert_eq!(book.dial_candidates(now, 1_000, 8, NOBODY).len(), 1);
            book.on_connected(&peer(3));
        }
        assert_eq!(book.len(), 1);
    }

    #[test]
    fn responses_lead_with_the_local_record_and_skip_the_requester() {
        let me = identity(1);
        let mut book = book(8);
        book.add_local_address(PeerAddress::new(TRANSPORT_LIBP2P, "/ip4/10.0.0.1/tcp/4001"));
        book.insert(peer(3), record(3, 1), NOBODY);
        book.insert(peer(4), record(4, 1), NOBODY);

        let records = book.records_for(5, &me, &peer(3), 64 * 1024, EVERYBODY);
        let peers: Vec<PeerId> = records.iter().map(PeerRecord::peer_id).collect();
        assert_eq!(peers, vec![peer(1), peer(4)]);
        assert_eq!(records[0].verify(), Ok(()));
        assert_eq!(records[0].sequence, 5);

        // A changed address list gets a higher sequence number even if the
        // clock has not moved.
        book.add_local_address(PeerAddress::new(TRANSPORT_LIBP2P, "/ip4/10.0.0.9/tcp/4001"));
        let records = book.records_for(5, &me, &peer(3), 64 * 1024, EVERYBODY);
        assert_eq!(records[0].sequence, 6);
        assert_eq!(records[0].addresses.len(), 2);

        // Nodes that are not connected are not passed on.
        let records = book.records_for(5, &me, &peer(3), 64 * 1024, NOBODY);
        assert_eq!(records.len(), 1);
    }

    #[test]
    fn responses_respect_the_size_and_count_limits() {
        let me = identity(1);
        let mut book = book(200);
        for seed in 10..60 {
            book.insert(peer(seed + 100), record(seed, 1), NOBODY);
        }
        let all = book.records_for(0, &me, &peer(3), 64 * 1024, EVERYBODY);
        assert_eq!(all.len(), MAX_RECORDS_PER_RESPONSE);
        let small = book.records_for(0, &me, &peer(3), 400, EVERYBODY);
        assert_eq!(small.len(), 2);

        // Successive answers move through the list.
        let next = book.records_for(0, &me, &peer(3), 64 * 1024, EVERYBODY);
        assert_ne!(all, next);
    }
}
