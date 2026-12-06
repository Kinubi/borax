use rp_core::{ models::block::Block, traits::{ FromBytes, ToBytes } };
use rp_core::models::transaction::Transaction;
use serde::{ Deserialize, Serialize };
use alloc::vec::Vec;

#[derive(Serialize, Deserialize, Debug)]
pub enum NetworkMessage {
    AnnounceRequest(AnnounceRequest),
    SyncRequest(SyncRequest),
    SyncResponse(SyncResponse),
    AnnounceResponse(AnnounceResponse),
}

#[derive(Serialize, Deserialize, Debug)]
pub struct SyncRequest {
    pub from_height: u64,
    pub to_height: u64,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct SyncResponse {
    pub blocks: Vec<Block>,
    pub has_more: bool,
    pub next_height: Option<u64>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct AnnounceRequest {
    pub kind: AnnounceKind,
}

#[derive(Serialize, Deserialize, Debug)]
pub enum AnnounceKind {
    NewTransaction(Transaction),
    NewBlock(Block),
}

#[derive(Serialize, Deserialize, Debug)]
pub struct AnnounceResponse {
    pub accepted: bool,
}

impl AnnounceRequest {
    pub fn transaction(transaction: Transaction) -> Self {
        Self {
            kind: AnnounceKind::NewTransaction(transaction),
        }
    }

    pub fn block(block: Block) -> Self {
        Self {
            kind: AnnounceKind::NewBlock(block),
        }
    }
}

impl ToBytes for NetworkMessage {
    fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("network message serialization should succeed")
    }
}

impl ToBytes for SyncRequest {
    fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("sync request serialization should succeed")
    }
}

impl ToBytes for SyncResponse {
    fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("sync response serialization should succeed")
    }
}

impl ToBytes for AnnounceRequest {
    fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("announce request serialization should succeed")
    }
}

impl ToBytes for AnnounceResponse {
    fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("announce response serialization should succeed")
    }
}

impl FromBytes for NetworkMessage {
    fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        postcard::from_bytes(bytes).map_err(|_| "invalid network message")
    }
}

impl FromBytes for SyncRequest {
    fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        postcard::from_bytes(bytes).map_err(|_| "invalid sync request")
    }
}

impl FromBytes for SyncResponse {
    fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        postcard::from_bytes(bytes).map_err(|_| "invalid sync response")
    }
}

impl FromBytes for AnnounceRequest {
    fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        postcard::from_bytes(bytes).map_err(|_| "invalid announce request")
    }
}

impl FromBytes for AnnounceResponse {
    fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        postcard::from_bytes(bytes).map_err(|_| "invalid announce response")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp_core::crypto::{ Generate, Signer, SigningKey };
    use rp_core::models::transaction::TransactionData;
    use rp_core::traits::Hashable;

    #[test]
    fn test_sync_request_round_trip() {
        let request = SyncRequest {
            from_height: 5,
            to_height: 10,
        };

        let encoded = request.to_bytes();
        let decoded = SyncRequest::from_bytes(&encoded).unwrap();

        assert_eq!(decoded.from_height, 5);
        assert_eq!(decoded.to_height, 10);
    }

    #[test]
    fn test_network_message_transaction_round_trip() {
        let mut csprng = rand::rng();
        let sender = SigningKey::generate_from_rng(&mut csprng);
        let receiver = SigningKey::generate_from_rng(&mut csprng);

        let mut transaction = Transaction {
            sender: sender.verifying_key().clone(),
            data: TransactionData::Transfer {
                receiver: receiver.verifying_key().clone(),
                amount: 25,
            },
            sequence: 1,
            fee: 2,
            signature: None,
        };
        let hash = transaction.hash();
        transaction.signature = Some(sender.sign(&hash));

        let encoded = NetworkMessage::AnnounceRequest(
            AnnounceRequest::transaction(transaction.clone())
        ).to_bytes();
        let decoded = NetworkMessage::from_bytes(&encoded).unwrap();

        match decoded {
            NetworkMessage::AnnounceRequest(request) =>
                match request.kind {
                    AnnounceKind::NewTransaction(decoded_tx) => {
                        assert_eq!(decoded_tx.sender, transaction.sender);
                        assert_eq!(decoded_tx.sequence, transaction.sequence);
                        assert_eq!(decoded_tx.fee, transaction.fee);
                        assert_eq!(decoded_tx.signature, transaction.signature);
                    }
                    _ => panic!("expected transaction announce"),
                }
            _ => panic!("expected transaction message"),
        }
    }
}
