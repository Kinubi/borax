use rp_core::errors::BlockError;

#[derive(Debug, PartialEq, Eq)]
pub enum NodeError {
    BlockError(BlockError),
    ParentBlockNotFoundError,
    ParentSnapshotNotFoundError,
    BlockStorageError,
    StateStorageError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    Event,
    Network,
    Storage,
    Wake,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ManagerError {
    ChannelClosed(ChannelKind),
}

#[derive(Debug, PartialEq, Eq)]
pub enum ContractError {
    Storage,
    Transport,
    Wake,
    Identity,
    Other,
}
