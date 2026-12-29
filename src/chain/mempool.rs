//! The txs waiting for a block, oldest first: one pool for every fork. The manager checks a tx
//! before it gets here and tells the pool when the best tip moves. See design §7.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use crate::chain::MAX_BLOCK_BYTES;
use crate::chain::block::{Block, Tx};
use crate::chain::codec::serialize;
use crate::chain::types::TxId;

/// How many bytes of encoded txs arrivals may fill; a node limit, which peers needn't agree on.
/// 16 MB, 128 full blocks: more than the 121 blocks a tx can wait for. See design §7.
pub const MAX_MEMPOOL_BYTES: usize = 128 * MAX_BLOCK_BYTES;

pub struct MempoolEntry {
    pub id: TxId,
    /// The tx's encoded length: what it adds to a block and to the pool.
    pub size: usize,
    pub tx: Tx,
}

impl MempoolEntry {
    /// Sizes `tx` and takes its ID, in that order: `Tx::id` panics on a tx too big for a block, and
    /// the bytes it hashes are 32 shorter than the encoding, the genesis ID in place of the
    /// signature, so a tx that encodes has an ID. `Oversize` otherwise.
    pub fn new(tx: Tx) -> Result<Self, MempoolError> {
        let size = serialize(&tx).map_err(|_| MempoolError::Oversize)?.len();
        Ok(Self {
            id: tx.id(),
            size,
            tx,
        })
    }
}

#[derive(thiserror::Error, Debug, PartialEq, Eq)]
pub enum MempoolError {
    /// Only a tx that didn't come through the codec can be this big: decoding caps at
    /// `MAX_BLOCK_BYTES`. Checked so `Tx::id` can't panic.
    #[error("the tx does not encode within {MAX_BLOCK_BYTES} bytes")]
    Oversize,
    #[error("tx {0:?} is already in the mempool")]
    Duplicate(TxId),
    #[error("the mempool has no room for tx {0:?}")]
    Full(TxId),
}

pub struct Mempool {
    /// Oldest first, the order block building takes them in. An arrival joins at the back and a
    /// reorg's txs go in at the front. See design §7.
    txs: VecDeque<MempoolEntry>,
    /// The IDs in `txs`.
    ids: HashSet<TxId>,
    /// The sizes in `txs`, summed.
    bytes: usize,
}

impl Mempool {
    pub fn new() -> Self {
        Self {
            txs: VecDeque::new(),
            ids: HashSet::new(),
            bytes: 0,
        }
    }

    pub fn contains(&self, id: TxId) -> bool {
        self.ids.contains(&id)
    }

    /// Whether an arriving tx of `size` bytes fits under `MAX_MEMPOOL_BYTES`.
    pub fn has_room(&self, size: usize) -> bool {
        self.bytes + size <= MAX_MEMPOOL_BYTES
    }

    /// Adds an arriving tx as the newest. The manager has checked that it isn't held and that it
    /// fits.
    pub fn insert(&mut self, entry: MempoolEntry) {
        self.ids.insert(entry.id);
        self.bytes += entry.size;
        self.txs.push_back(entry);
    }

    /// Moves the pool to a new best tip, whose `seen_txs` and height the caller passes. A tx is
    /// live on it unless the tip has seen it or its `valid_until_height` is at most `height`. Every
    /// held tx that isn't live is dropped. The live txs of `disconnected`, the blocks the best
    /// chain left, newest first, go in ahead of everything held, in the order their blocks had them
    /// and whatever the cap. See design §5 and §7.
    pub fn on_reorg(
        &mut self,
        disconnected: &[Arc<Block>],
        seen: &imbl::HashSet<TxId>,
        height: u64,
    ) {
        let is_live = |entry: &MempoolEntry| {
            !seen.contains(&entry.id) && entry.tx.valid_until_height > height
        };
        self.txs.retain(|entry| {
            let live = is_live(entry);
            if !live {
                self.ids.remove(&entry.id);
                self.bytes -= entry.size;
            }
            live
        });
        for tx in disconnected.iter().flat_map(|block| block.txs.iter().rev()) {
            let entry = MempoolEntry::new(tx.clone()).expect("a tx from a block always encodes");
            if is_live(&entry) {
                self.ids.insert(entry.id);
                self.bytes += entry.size;
                self.txs.push_front(entry);
            }
        }
    }

    /// Oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &MempoolEntry> {
        self.txs.iter()
    }
}
