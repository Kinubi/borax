use super::{
    ErrorCode, FRAME_OVERHEAD, Hash, NodeEngine, Notification, PeerId, Request, RequestKind,
    Response, Vec,
};

pub(super) struct Download {
    pin: Hash,
    total: Option<u32>,
    bytes: Vec<u8>,
}

impl Download {
    pub(super) fn new(pin: Hash) -> Self {
        Self {
            pin,
            total: None,
            bytes: Vec::new(),
        }
    }
}

impl NodeEngine {
    fn chunk_limit(&self, peer: PeerId) -> usize {
        self.peers.get(&peer).map_or(0, |entry| {
            (entry.info.max_frame_len.min(self.config.max_frame_len) as usize)
                .saturating_sub(FRAME_OVERHEAD)
        })
    }

    pub(super) fn serve_checkpoint(&mut self, peer: PeerId, pin: Hash, offset: u32) -> Response {
        match self.chain.checkpoint_chunk(
            pin,
            offset as usize,
            self.chunk_limit(peer),
            self.config.max_checkpoint_bytes,
        ) {
            Ok(Some((total, bytes))) => Response::Checkpoint { total, bytes },
            Ok(None) => Response::Error(ErrorCode::BadRequest),
            Err(_) => {
                self.notify(Notification::StorageError);
                Response::Error(ErrorCode::Unsupported)
            }
        }
    }

    pub(super) fn continue_checkpoint(&mut self, now_ms: u64) {
        let Some(download) = &self.download else {
            return;
        };
        if self
            .requests
            .values()
            .any(|p| p.kind == RequestKind::Checkpoint)
        {
            return;
        }
        let Some((&peer, entry)) = self
            .peers
            .iter_mut()
            .filter(|(_, p)| p.checkpoint_retry.is_some_and(|at| at <= now_ms))
            .min_by_key(|(_, p)| p.checkpoint_retry)
        else {
            return;
        };
        // A failure or timeout leaves this peer on cooldown. A good chunk
        // makes it eligible immediately, without restarting the download.
        entry.checkpoint_retry = Some(now_ms.saturating_add(self.config.request_timeout_ms.max(1)));
        let request = Request::Checkpoint {
            pin: download.pin,
            offset: download.bytes.len() as u32,
        };
        self.send_request(now_ms, peer, RequestKind::Checkpoint, request);
    }

    pub(super) fn on_checkpoint(&mut self, now_ms: u64, peer: PeerId, total: u32, bytes: Vec<u8>) {
        let limit = self.chunk_limit(peer);
        let Some(download) = &mut self.download else {
            return;
        };
        let pin = download.pin;
        let remaining = (total as usize).saturating_sub(download.bytes.len());
        if total > self.config.max_checkpoint_bytes
            || bytes.is_empty()
            || bytes.len() != remaining.min(limit)
            || download.total.is_some_and(|size| size != total)
        {
            log::warn!("invalid checkpoint chunk");
            *download = Download::new(pin);
            return;
        }
        download.total = Some(total);
        download.bytes.extend_from_slice(&bytes);
        if download.bytes.len() < total as usize {
            if let Some(entry) = self.peers.get_mut(&peer) {
                entry.checkpoint_retry = Some(0);
            }
            return;
        }
        match self.chain.install_checkpoint(pin, &download.bytes) {
            Ok(Some(transactions)) => {
                self.download = None;
                if self.peers[&peer].head_height == 0 {
                    self.send_request(now_ms, peer, RequestKind::Status, Request::Status);
                }
                self.notify(Notification::HeadChanged {
                    height: self.chain.head().height,
                    slot: self.chain.head().slot,
                    hash: self.chain.head_hash(),
                    transactions,
                    reverted: 0,
                });
                log::info!(
                    "installed trusted checkpoint at height {}",
                    self.chain.head().height
                );
            }
            Ok(None) => {
                log::warn!("checkpoint verification failed");
                *download = Download::new(pin);
            }
            Err(_) => {
                *download = Download::new(pin);
                self.notify(Notification::StorageError);
            }
        }
    }
}
