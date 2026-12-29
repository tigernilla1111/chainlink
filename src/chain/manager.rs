//! Accepting a block. Each block ends one of five ways (design §4):
//! - Dropped (`AlreadySeen`, `BelowHorizon`): already stored, held as an orphan or known
//!   invalid, or on a parent below the finality horizon, or at or below the horizon itself on
//!   a parent that isn't stored.
//! - Rejected: its header fails, or its body doesn't match the header's root. Not remembered,
//!   so the same block is checked again if it comes back.
//! - Held (`Orphaned`): its parent is unknown and its height is above the horizon, so it waits
//!   in the orphan pool.
//! - Remembered as invalid: it fails against its parent, in its txs or when applied, and so
//!   does every orphan waiting on it.
//! - Stored (`Stored`): everything else. The best tip has the most work; on a tie, the lower
//!   block ID wins.
//!
//! A reorg only changes `best`; nothing is undone. Once an arrival is stored, with the orphans
//! it released, pruning drops the forks that can never win, the weakest forks past `MAX_TIPS`,
//! the states below the horizon and the blocks more than `R` below it. The mempool comes with
//! the roadmap's mempool and block building item. See design §4, §5 and §6.

use std::cmp::Reverse;
use std::sync::Arc;

use primitive_types::U256;

use crate::chain::block::Block;
use crate::chain::state::{ChainState, TxError, apply_block};
use crate::chain::store::{BlockNode, BlockStore, StoreError};
use crate::chain::types::BlockId;
use crate::chain::validate::{BlockError, check_header, check_parent, check_root, check_txs};
use crate::chain::{FINALITY_DEPTH, GENESIS_ID, MEDIAN_BLOCKS, genesis_block};

/// How many forks the node tracks at once; a node limit, which peers needn't agree on. See
/// design §1 and §6.
pub const MAX_TIPS: usize = 64;

pub struct ChainManager {
    store: BlockStore,
    best: BlockId,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Accepted {
    /// Stored, with any orphans it unblocked; `best` may have moved, and pruning may already
    /// have dropped the block again.
    Stored,
    /// Held until its parent arrives.
    Orphaned,
    /// Already stored, held as an orphan or known invalid: nothing changed.
    AlreadySeen,
    /// Its parent is below the finality horizon, where no fork the node would follow can start,
    /// or isn't stored while its own height is at or below the horizon: neither stored, held nor
    /// remembered.
    BelowHorizon,
}

#[derive(thiserror::Error, Debug, PartialEq, Eq)]
pub enum ValidationError {
    #[error(transparent)]
    Block(#[from] BlockError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Tx(#[from] TxError),
    #[error("parent {0:?} is known invalid")]
    InvalidParent(BlockId),
}

impl ChainManager {
    /// Genesis alone, as the best tip.
    pub fn new() -> Self {
        Self {
            store: BlockStore::new(genesis_block(), ChainState::genesis()),
            best: GENESIS_ID,
        }
    }

    /// Drops a block already seen, then one whose header fails on its own or whose body misses
    /// its root, without remembering it; holds one whose parent is unknown, unless its height is
    /// at or below the finality horizon; drops that one, and one whose parent is below the
    /// horizon, again without remembering it; and otherwise checks it against its parent and its
    /// txs, applies it and stores it, does the same for the orphans it unblocks, then prunes.
    /// `now` is the local clock in Unix seconds, read by the clock check and the orphan age cap.
    /// A block that fails from here on, or whose parent is known invalid, is remembered as
    /// invalid without being applied, and so is every orphan waiting on it. See design §4 and §6.
    pub fn accept(&mut self, block: Arc<Block>, now: u64) -> Result<Accepted, ValidationError> {
        self.store.drop_expired_orphans(now);
        let id = block.header.id();
        if self.store.has_seen(id, &block) {
            return Ok(Accepted::AlreadySeen);
        }
        // Before the pool, so every orphan carries real work and the body its header commits to:
        // `has_seen` matches a held block by its header alone.
        check_header(&block, now)?;
        check_root(&block)?;
        // A known-invalid parent counts as known, so its child is marked, not held.
        let parent = block.header.parent;
        let result = if self.store.is_invalid(parent) {
            Err(ValidationError::InvalidParent(parent))
        } else if self.store.get(parent).is_some() {
            self.apply_and_store(block)
        } else if block.header.height <= self.horizon() {
            // Never held: its parent would be below the horizon, where no block keeps a state to
            // build on, so it can never be stored, and an old block of the best chain costs
            // nothing to send again. The height is a safe test only here, on an arriving block:
            // nothing has been stored since the last prune. See design §4.
            Ok(Accepted::BelowHorizon)
        } else {
            self.store.hold_orphan(block, now);
            return Ok(Accepted::Orphaned);
        };
        self.settle(id, result.is_ok());
        // Once per arrival, not per block: pruning between the blocks one arrival releases would
        // let the order they were held in, not their work, decide which chain is kept. See
        // design §6.
        if result == Ok(Accepted::Stored) {
            self.prune();
        }
        result
    }

    /// Marks `id` invalid if it failed, then works down through the orphans waiting on it: those
    /// under a stored block are applied and stored, those under a failed one are marked with it,
    /// since a child of an invalid block is invalid, and those under a block dropped as
    /// `BelowHorizon` are dropped with it, unmarked. A work-list, not recursion: a chain of orphans
    /// can be as long as the pool allows. See design §4.
    fn settle(&mut self, id: BlockId, ok: bool) {
        let mut settled = vec![(id, ok)];
        while let Some((parent, parent_ok)) = settled.pop() {
            if !parent_ok {
                self.store.mark_invalid(parent);
            }
            for orphan in self.store.take_orphans(parent) {
                let id = orphan.header.id();
                let ok = parent_ok && self.apply_and_store(orphan).is_ok();
                settled.push((id, ok));
            }
        }
    }

    /// Drops a block whose parent has no state to build on, before any check that would
    /// remember it: the parent is below the finality horizon, or isn't stored because it was
    /// itself dropped as `BelowHorizon`. Otherwise checks the block against its parent, height then
    /// timestamp, and its txs on their own, then builds its state on the parent's and stores it.
    /// A failed check or apply stores nothing, and the caller remembers the block: every failure
    /// here is one that follows from the header or from txs it committed to, since the header and
    /// the root were checked before the block could get here. See design §4, steps 4 to 8.
    fn apply_and_store(&mut self, block: Arc<Block>) -> Result<Accepted, ValidationError> {
        // The parent's state, not its height: while one arrival's orphans are stored, the horizon
        // can rise past a parent that keeps its state until the prune, and a height test would
        // drop whichever chain is stored second, whatever its work. See design §4.
        let parent_state = self
            .store
            .get(block.header.parent)
            .and_then(|parent| parent.state.as_ref());
        let Some(parent_state) = parent_state else {
            return Ok(Accepted::BelowHorizon);
        };
        let parent = self.store.parent_of(&block)?;
        check_parent(&block.header, &self.recent_timestamps(parent))?;
        check_txs(&block)?;
        let state = apply_block(parent_state, &block)?;
        self.on_new_valid_block(block, state);
        Ok(Accepted::Stored)
    }

    /// `parent`'s timestamp, then its ancestors', newest first, at most `MEDIAN_BLOCKS` of them
    /// and fewer near genesis. See design §4, step 5.
    fn recent_timestamps(&self, parent: &BlockNode) -> Vec<u64> {
        std::iter::successors(Some(parent), |node| {
            self.store.get(node.block.header.parent)
        })
        .take(MEDIAN_BLOCKS)
        .map(|node| node.block.header.timestamp)
        .collect()
    }

    /// Stores the block and makes it the best tip if it has more work than the best, or the same
    /// work and a lower ID. See design §5.
    fn on_new_valid_block(&mut self, block: Arc<Block>, state: ChainState) -> BlockId {
        let id = self
            .store
            .insert(block, state)
            .expect("validated, so insert can't fail");
        if self.rank(id) < self.rank(self.best) {
            self.best = id;
        }
        id
    }

    /// A block's place in fork choice's order, the best lowest: most work first, then the lower
    /// ID. Fork choice and the fork cap both go by it, so the cap never drops the best tip. See
    /// design §5 and §6.
    fn rank(&self, id: BlockId) -> (Reverse<U256>, BlockId) {
        (Reverse(self.work(id)), id)
    }

    /// Drops the forks that can never win, then the weakest forks past `MAX_TIPS`, the highest ID
    /// on a tie, then the states below the horizon and the blocks more than `R` below it. A
    /// dropped state is never rebuilt, which is safe while the horizon never moves down: every
    /// block has the same work, so the best height only rises, until Phase 2's retarget. Logging
    /// a dead fork with nearly the best chain's work comes with Phase 2's fork measurements. See
    /// design §6.
    fn prune(&mut self) {
        let horizon = self.horizon();
        let at_horizon = self.ancestor_at(self.best, horizon);

        // A fork whose fork point is below the horizon doesn't pass through the best chain's
        // block there. Each tip gets one walk down to the horizon's height and the cap one sort:
        // an arrival can release as many tips as the orphan pool holds, so nothing here may scan
        // the best chain or the other tips once per tip.
        let (mut live, dead): (Vec<BlockId>, Vec<BlockId>) = self
            .store
            .tips()
            .iter()
            .partition(|&&tip| self.ancestor_at(tip, horizon) == at_horizon);
        live.sort_by_cached_key(|&tip| self.rank(tip));
        for tip in dead.into_iter().chain(live.into_iter().skip(MAX_TIPS)) {
            self.store.drop_branch(tip);
        }

        // The horizon's state keeps its last `R + 1` blocks, so its oldest is the lowest block
        // still needed. See design §8.
        let state = self.store.get(at_horizon).expect("stored").state.as_ref();
        let state = state.expect("the horizon never moves down, so its block keeps its state");
        let (_, oldest) = state.blocks.get_min().expect("a state keeps its own block");
        self.store.advance_finalized(at_horizon, oldest.header.id());
    }

    /// The finality horizon: the best height less `FINALITY_DEPTH`, 0 while the chain is shorter.
    /// See design §1.
    fn horizon(&self) -> u64 {
        self.height(self.best).saturating_sub(FINALITY_DEPTH)
    }

    /// `id`'s ancestor at `height`, or `id` itself if it is no higher. Panics if `height` is below
    /// the lowest stored block, which the horizon never is.
    fn ancestor_at(&self, id: BlockId, height: u64) -> BlockId {
        std::iter::successors(self.store.get(id), |node| {
            self.store.get(node.block.header.parent)
        })
        .find(|node| node.block.header.height <= height)
        .expect("the horizon is at or above the lowest stored block")
        .id
    }

    fn height(&self, id: BlockId) -> u64 {
        self.store.get(id).expect("stored").block.header.height
    }

    fn work(&self, id: BlockId) -> U256 {
        self.store.get(id).expect("stored").total_work
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::num::NonZeroU64;

    use bytes::Bytes;
    use ed25519_dalek::{Signer, SigningKey};
    use imbl::OrdMap;
    use rand::rngs::StdRng;
    use rand::seq::{IndexedRandom, SliceRandom};
    use rand::{Rng, SeedableRng};

    use super::*;
    use crate::chain::block::{BlockHeader, Tx, TxPayload};
    use crate::chain::store::{MAX_ORPHAN_AGE, MAX_ORPHANS, MAX_ORPHANS_PER_PARENT};
    use crate::chain::types::{AccountId, Hash, Signature};
    use crate::chain::validate::merkle_root;
    use crate::chain::{DIFFICULTY, GENESIS_HEADER, MAX_TIMESTAMP_AHEAD, TX_TTL};

    const A: u8 = 1;
    const NOW: u64 = 1_767_225_630; // genesis + 30 s, the clock every test passes

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    /// A post by `author`'s key. The body is the nonce in decimal, so every post has its own ID
    /// and any nonce is UTF-8.
    fn post(author: u8, valid_until_height: u64, nonce: u64) -> Tx {
        let mut tx = Tx {
            author: AccountId(key(author).verifying_key().to_bytes()),
            valid_until_height,
            payload: TxPayload::CreatePost {
                body: Bytes::from(nonce.to_string()),
            },
            signature: Signature::from_bytes(&[0; 64]),
        };
        tx.signature = key(author).sign(&tx.signed_bytes());
        tx
    }

    /// A header on `parent` at `height` committing to `txs`, a second a block: after its parent
    /// chain's median, and within `MAX_TIMESTAMP_AHEAD` of `NOW` up to height 162 (`NOW` is
    /// genesis + 30, and `MAX_TIMESTAMP_AHEAD` is 132), where the trees here reach at most 150.
    fn header(parent: BlockId, height: u64, txs: &[Tx]) -> BlockHeader {
        BlockHeader {
            parent,
            height,
            timestamp: GENESIS_HEADER.timestamp + height,
            tx_root: merkle_root(txs),
            difficulty: DIFFICULTY,
            nonce: 0,
        }
    }

    /// `header` with the first nonce from its own whose hash meets `DIFFICULTY`, about 16 tries
    /// at the test value. See design §3.
    fn mine(mut header: BlockHeader, txs: Vec<Tx>) -> Arc<Block> {
        let target = U256::MAX / DIFFICULTY.get();
        while U256::from_big_endian(&header.id().0.0) > target {
            header.nonce += 1;
        }
        Arc::new(Block { header, txs })
    }

    /// `header` with the first nonce from its own whose hash misses `DIFFICULTY`: 15 in 16 do.
    fn unmined(mut header: BlockHeader, txs: Vec<Tx>) -> Arc<Block> {
        let target = U256::MAX / DIFFICULTY.get();
        while U256::from_big_endian(&header.id().0.0) <= target {
            header.nonce += 1;
        }
        Arc::new(Block { header, txs })
    }

    fn block(parent: BlockId, height: u64, txs: Vec<Tx>) -> Arc<Block> {
        mine(header(parent, height, &txs), txs)
    }

    /// A block with one post of its own, numbered `k`, so blocks on one parent differ and every
    /// fork has its own state.
    fn sibling(parent: BlockId, height: u64, k: u64) -> Arc<Block> {
        block(parent, height, vec![post(A, height + TX_TTL, k)])
    }

    /// A tree's blocks, parents first: each goes on the last one half the time, else on any
    /// earlier block, with one post of its own so every fork has its own state.
    fn random_blocks(seed: u64, n: usize) -> Vec<Arc<Block>> {
        let mut rng = StdRng::seed_from_u64(seed);
        let mut blocks = vec![genesis_block()];
        for k in 1..=n as u64 {
            let parent = if rng.random_bool(0.5) {
                blocks.last().unwrap()
            } else {
                blocks.choose(&mut rng).unwrap()
            };
            let (parent, height) = (parent.header.id(), parent.header.height + 1);
            blocks.push(sibling(parent, height, k));
        }
        blocks.split_off(1)
    }

    /// Accepts a tree block by block: each goes on the last one 85 times in 100, which makes the
    /// best chain taller than FINALITY_DEPTH, else on any stored block at or above the horizon,
    /// the only blocks a new one is stored on. `check` runs on genesis alone and after each
    /// accept, with every ID so far in order. Returns how often the best tip moved to a fork with
    /// more work, how often a new tip tied the best's work and took its place, and how often one
    /// tied it and didn't.
    fn random_tree(
        seed: u64,
        n: usize,
        mut check: impl FnMut(&ChainManager, &[BlockId]),
    ) -> (usize, usize, usize) {
        let mut rng = StdRng::seed_from_u64(seed);
        let mut manager = ChainManager::new();
        let mut ids = vec![GENESIS_ID];
        let (mut reorgs, mut won, mut lost) = (0, 0, 0);
        check(&manager, &ids);
        for k in 1..=n as u64 {
            let parent = if rng.random_bool(0.85) {
                *ids.last().unwrap()
            } else {
                let horizon = manager.height(manager.best).saturating_sub(FINALITY_DEPTH);
                let live: Vec<BlockId> = ids
                    .iter()
                    .copied()
                    .filter(|&id| {
                        let node = manager.store.get(id);
                        node.is_some_and(|node| node.block.header.height >= horizon)
                    })
                    .collect();
                *live.choose(&mut rng).unwrap()
            };
            let height = manager.height(parent) + 1;
            let block = sibling(parent, height, k);
            let id = block.header.id();
            // Read first: a reorg can lift the horizon past the old best's fork point and drop it.
            let (before, before_work) = (manager.best, manager.work(manager.best));
            let outcome = manager.accept(block, NOW);
            assert_eq!(outcome, Ok(Accepted::Stored), "seed {seed}, block {k}");
            let tied = manager.work(id) == before_work;
            reorgs += (!tied && manager.best != before && parent != before) as usize;
            won += (tied && manager.best == id) as usize;
            lost += (tied && manager.best != id) as usize;
            ids.push(id);
            check(&manager, &ids);
        }
        assert!(
            manager.height(manager.best) > FINALITY_DEPTH,
            "seed {seed} never grew taller than FINALITY_DEPTH"
        );
        assert!(
            ids.iter().any(|&id| manager.store.get(id).is_none()),
            "seed {seed} never dropped a fork"
        );
        (reorgs, won, lost)
    }

    /// Accepts an empty block on `parent` at each of `heights` in turn, each on the one before.
    /// Returns their IDs.
    fn extend(
        manager: &mut ChainManager,
        mut parent: BlockId,
        heights: std::ops::RangeInclusive<u64>,
    ) -> Vec<BlockId> {
        heights
            .map(|height| {
                let b = block(parent, height, vec![]);
                parent = b.header.id();
                assert_eq!(manager.accept(b, NOW), Ok(Accepted::Stored));
                parent
            })
            .collect()
    }

    /// `MAX_TIPS + 1` blocks on `parent`, lowest ID first: one more tip of equal work than the
    /// fork cap keeps.
    fn tied_tips(parent: BlockId, height: u64) -> Vec<Arc<Block>> {
        let mut blocks: Vec<_> = (0..=MAX_TIPS as u64)
            .map(|k| sibling(parent, height, k))
            .collect();
        blocks.sort_by_key(|block| block.header.id());
        blocks
    }

    /// From `id` down to block 1, both included.
    fn ancestors(store: &BlockStore, mut id: BlockId) -> Vec<BlockId> {
        let mut chain = vec![];
        while id != GENESIS_ID {
            chain.push(id);
            id = store.get(id).unwrap().block.header.parent;
        }
        chain
    }

    #[test]
    fn best_is_the_lowest_id_tip_with_the_most_work() {
        for seed in 0..3 {
            let (reorgs, won, lost) = random_tree(seed, 150, |manager, ids| {
                let n = ids.len() - 1;
                let tips = manager.store.tips();
                let most = tips.iter().map(|&t| manager.work(t)).max().unwrap();
                // The ID read as a big-endian number, not through `BlockId`'s `Ord`, which the code
                // uses. See design §5.
                let expected = tips
                    .iter()
                    .filter(|&&t| manager.work(t) == most)
                    .min_by_key(|t| U256::from_big_endian(&t.0.0));
                assert_eq!(Some(&manager.best), expected, "seed {seed}, {n} blocks");
            });
            assert!(reorgs > 0, "seed {seed} never reorged on more work");
            assert!(won > 0, "seed {seed}: no new tip won a tie");
            assert!(lost > 0, "seed {seed}: no new tip lost a tie");
        }
    }

    #[test]
    fn best_state_matches_a_replay_along_the_best_chain() {
        for seed in 0..3 {
            let (reorgs, ..) = random_tree(seed, 150, |manager, ids| {
                let n = ids.len() - 1;
                let store = &manager.store;
                let replayed = ancestors(store, manager.best)
                    .into_iter()
                    .rev()
                    .fold(ChainState::genesis(), |state, id| {
                        apply_block(&state, &store.get(id).unwrap().block).unwrap()
                    });
                let stored = store.get(manager.best).unwrap().state.as_ref();
                assert_eq!(stored, Some(&replayed), "seed {seed}, {n} blocks");
            });
            assert!(reorgs > 0, "seed {seed} never reorged");
        }
    }

    #[test]
    fn any_arrival_order_gives_the_same_tree_and_best_tip() {
        for seed in [22, 57, 191] {
            let mut rng = StdRng::seed_from_u64(seed);
            let blocks = random_blocks(seed, 60);
            // At most MAX_ORPHANS_PER_PARENT children each, and 60 blocks, under MAX_ORPHANS, at
            // one clock reading, so no cap drops an orphan and the shuffled run can store every
            // block.
            let mut children: HashMap<BlockId, usize> = HashMap::new();
            for block in &blocks {
                *children.entry(block.header.parent).or_default() += 1;
            }
            for (k, block) in (1..).zip(&blocks) {
                let n = children.get(&block.header.id()).copied().unwrap_or(0);
                assert!(
                    n <= MAX_ORPHANS_PER_PARENT,
                    "seed {seed}: block {k} has {n} children"
                );
            }

            let mut in_order = ChainManager::new();
            for (k, block) in (1..).zip(&blocks) {
                let outcome = in_order.accept(Arc::clone(block), NOW);
                assert_eq!(outcome, Ok(Accepted::Stored), "seed {seed}, block {k}");
            }
            // No taller than FINALITY_DEPTH, and 60 blocks can't make more than MAX_TIPS tips, so
            // pruning drops nothing in either order.
            assert!(
                in_order.height(in_order.best) <= FINALITY_DEPTH,
                "seed {seed}: the tree is taller than FINALITY_DEPTH"
            );
            // Every block has the same work, so the tips at the best height tie, and the best isn't
            // the first of them in delivery order, so a tie that went to the tip stored first would
            // end the in-order run on another tip. If a fixture change breaks this, pick other
            // seeds.
            let best_work = in_order.work(in_order.best);
            let first_tied = blocks
                .iter()
                .map(|block| block.header.id())
                .find(|&id| in_order.store.tips().contains(&id) && in_order.work(id) == best_work)
                .expect("the best tip is one of the blocks");
            assert_ne!(
                first_tied, in_order.best,
                "seed {seed}: the best is the first tied tip delivered in order"
            );

            let mut shuffled = blocks.clone();
            shuffled.shuffle(&mut rng);
            let mut manager = ChainManager::new();
            let mut arrived = HashSet::new();
            let (mut orphaned, mut chained) = (0, 0);
            for block in &shuffled {
                let outcome = manager.accept(Arc::clone(block), NOW);
                assert!(
                    matches!(outcome, Ok(Accepted::Stored | Accepted::Orphaned)),
                    "seed {seed}: {outcome:?}"
                );
                let held = outcome == Ok(Accepted::Orphaned);
                orphaned += held as usize;
                // Held, so its parent isn't stored; arrived already, so that parent is held too.
                chained += (held && arrived.contains(&block.header.parent)) as usize;
                arrived.insert(block.header.id());
            }

            for block in &blocks {
                let id = block.header.id();
                assert!(manager.store.get(id).is_some(), "seed {seed}");
            }
            assert_eq!(manager.store.tips(), in_order.store.tips(), "seed {seed}");
            assert_eq!(manager.best, in_order.best, "seed {seed}");
            assert!(orphaned > 0, "seed {seed} never orphaned");
            assert!(chained > 0, "seed {seed} never chained orphans");
        }
    }

    #[test]
    fn blocks_already_stored_or_held_are_dropped() {
        let mut manager = ChainManager::new();
        let a = block(GENESIS_ID, 1, vec![]);
        let o = block(BlockId(Hash([9; 32])), 1, vec![]);
        assert_eq!(manager.accept(Arc::clone(&a), NOW), Ok(Accepted::Stored));
        assert_eq!(manager.accept(Arc::clone(&o), NOW), Ok(Accepted::Orphaned));
        for block in [Arc::clone(&a), o] {
            let tips = manager.store.tips().clone();

            assert_eq!(manager.accept(block, NOW), Ok(Accepted::AlreadySeen));
            assert_eq!(manager.best, a.header.id());
            assert_eq!(manager.store.tips(), &tips);
        }
    }

    #[test]
    fn bad_blocks_and_their_descendants_are_rejected_and_store_nothing() {
        let mut manager = ChainManager::new();
        let p = post(A, 1 + TX_TTL, 1);
        let a = block(GENESIS_ID, 1, vec![p.clone()]);
        assert_eq!(manager.accept(Arc::clone(&a), NOW), Ok(Accepted::Stored));
        let a = a.header.id();
        let high = block(a, 3, vec![]);
        let b = block(a, 2, vec![p.clone()]);
        let b_id = b.header.id();
        let c = block(b_id, 3, vec![]);
        let c_id = c.header.id();
        let d = block(c_id, 4, vec![]);
        let d_id = d.header.id();
        let e = block(d_id, 5, vec![]);
        let bad = [
            // Would trip `apply_block`'s height assert if it got that far.
            (
                Arc::clone(&high),
                Err(ValidationError::Store(StoreError::BadHeight {
                    height: 3,
                    parent: 1,
                })),
            ),
            // A failed check against the parent's header is remembered. See design §4.
            (high, Ok(Accepted::AlreadySeen)),
            // Any child of `a` would become best had it been stored.
            (
                Arc::clone(&b),
                Err(ValidationError::Tx(TxError::Replay(p.id()))),
            ),
            // Remembered, so it's dropped as already seen before it could be applied again.
            (b, Ok(Accepted::AlreadySeen)),
            // `c` hasn't arrived.
            (d, Ok(Accepted::Orphaned)),
            // Marked, not held, and `d` with it.
            (c, Err(ValidationError::InvalidParent(b_id))),
            // So `d` was taken out of the pool and marked.
            (e, Err(ValidationError::InvalidParent(d_id))),
        ];
        for (block, outcome) in bad {
            let id = block.header.id();
            let tips = manager.store.tips().clone();

            assert_eq!(manager.accept(block, NOW), outcome);
            assert_eq!(manager.best, a);
            assert_eq!(manager.store.tips(), &tips);
            assert!(manager.store.get(id).is_none());
        }
    }

    #[test]
    fn orphans_of_a_block_that_fails_are_invalid_too() {
        let mut manager = ChainManager::new();
        let g = GENESIS_HEADER.timestamp;
        let p = block(GENESIS_ID, 1, vec![]);
        let p_id = p.header.id();
        // Its parent's timestamp, so it fails the median once p is known; its header alone passes.
        let bad = mine(
            BlockHeader {
                timestamp: g + 1,
                ..header(p_id, 2, &[])
            },
            vec![],
        );
        let c = block(bad.header.id(), 3, vec![]);
        let c_id = c.header.id();
        let d = block(c_id, 4, vec![]);
        assert_eq!(
            manager.accept(Arc::clone(&bad), NOW),
            Ok(Accepted::Orphaned)
        );
        // Waits on an orphan.
        assert_eq!(manager.accept(c, NOW), Ok(Accepted::Orphaned));

        assert_eq!(manager.accept(p, NOW), Ok(Accepted::Stored));
        assert_eq!(manager.store.tips(), &HashSet::from([p_id]));
        assert_eq!(manager.best, p_id);
        assert_eq!(manager.accept(bad, NOW), Ok(Accepted::AlreadySeen));
        assert_eq!(
            manager.accept(d, NOW),
            Err(ValidationError::InvalidParent(c_id))
        );
    }

    #[test]
    fn orphans_past_the_age_cap_are_dropped() {
        let mut manager = ChainManager::new();
        let pa = block(GENESIS_ID, 1, vec![post(A, 1 + TX_TTL, 1)]);
        let a = block(pa.header.id(), 2, vec![post(A, 2 + TX_TTL, 3)]);
        // Its parent is never sent, so only the age cap takes it out of the pool.
        let unknown = BlockId(Hash([9; 32]));
        let b = block(unknown, 2, vec![post(A, 2 + TX_TTL, 4)]);
        let a_id = a.header.id();
        assert_eq!(manager.accept(a, NOW), Ok(Accepted::Orphaned));
        assert_eq!(manager.accept(Arc::clone(&b), NOW), Ok(Accepted::Orphaned));

        // Exactly MAX_ORPHAN_AGE old: kept, and connected under its parent.
        let now = NOW + MAX_ORPHAN_AGE;
        assert_eq!(manager.accept(pa, now), Ok(Accepted::Stored));
        assert!(manager.store.get(a_id).is_some());

        // One second past: swept before it can count as seen, so it's held afresh.
        assert_eq!(manager.accept(b, now + 1), Ok(Accepted::Orphaned));
    }

    #[test]
    fn each_check_rejects_its_block_remembering_only_what_the_header_vouches_for() {
        let mut manager = ChainManager::new();
        let a = block(GENESIS_ID, 1, vec![]);
        let a_id = a.header.id();
        assert_eq!(manager.accept(a, NOW), Ok(Accepted::Stored));
        let g = GENESIS_HEADER.timestamp;
        let good = block(a_id, 2, vec![post(A, 2 + TX_TTL, 5)]);
        // The mined header commits to the zero signature, so the root matches and the tx fails.
        // Also out of its window at height 2, so the row fails as `Tx` unless the signatures are
        // checked before the state.
        let bad_sig = {
            let mut tx = post(A, 1, 6);
            tx.signature = Signature::from_bytes(&[0; 64]);
            block(a_id, 2, vec![tx])
        };
        let one = NonZeroU64::new(1).unwrap();
        let early = block(a_id, 2, vec![]);
        let ahead = g + 2 - MAX_TIMESTAMP_AHEAD - 1;
        let table = [
            // Checked before the work, so no mining needed.
            (
                Arc::new(Block {
                    header: BlockHeader {
                        difficulty: one,
                        ..header(a_id, 2, &[])
                    },
                    txs: vec![],
                }),
                NOW,
                Err(ValidationError::Block(BlockError::WrongDifficulty(one))),
                Err(ValidationError::Block(BlockError::WrongDifficulty(one))),
            ),
            // Also over a mismatched root: the header is checked before the root.
            (
                Arc::new(Block {
                    header: BlockHeader {
                        difficulty: one,
                        tx_root: Hash([7; 32]),
                        ..header(a_id, 2, &[])
                    },
                    txs: vec![],
                }),
                NOW,
                Err(ValidationError::Block(BlockError::WrongDifficulty(one))),
                Err(ValidationError::Block(BlockError::WrongDifficulty(one))),
            ),
            (
                unmined(header(a_id, 2, &[]), vec![]),
                NOW,
                Err(ValidationError::Block(BlockError::InsufficientWork)),
                Err(ValidationError::Block(BlockError::InsufficientWork)),
            ),
            (
                Arc::clone(&early),
                ahead,
                Err(ValidationError::Block(BlockError::TimestampAhead {
                    timestamp: g + 2,
                    now: ahead,
                })),
                Err(ValidationError::Block(BlockError::TimestampAhead {
                    timestamp: g + 2,
                    now: ahead,
                })),
            ),
            // The median of a's and genesis's timestamps is a's.
            (
                mine(
                    BlockHeader {
                        timestamp: g + 1,
                        ..header(a_id, 2, &[])
                    },
                    vec![],
                ),
                NOW,
                Err(ValidationError::Block(
                    BlockError::TimestampNotAfterMedian {
                        timestamp: g + 1,
                        median: g + 1,
                    },
                )),
                Ok(Accepted::AlreadySeen),
            ),
            // good's header over bad_sig's body: the root is checked before the signature, and a
            // mismatch isn't remembered, even over a tx that would be.
            (
                Arc::new(Block {
                    txs: bad_sig.txs.clone(),
                    ..(*good).clone()
                }),
                NOW,
                Err(ValidationError::Block(BlockError::TxRootMismatch {
                    header: good.header.tx_root,
                    txs: bad_sig.header.tx_root,
                })),
                Err(ValidationError::Block(BlockError::TxRootMismatch {
                    header: good.header.tx_root,
                    txs: bad_sig.header.tx_root,
                })),
            ),
            // A tx ID doesn't cover the signature, so the signed post's ID is this one's.
            (
                bad_sig,
                NOW,
                Err(ValidationError::Block(BlockError::BadSignature(
                    post(A, 1, 6).id(),
                ))),
                Ok(Accepted::AlreadySeen),
            ),
        ];
        for (block, now, first, second) in table {
            let id = block.header.id();
            let tips = manager.store.tips().clone();

            assert_eq!(manager.accept(Arc::clone(&block), now), first);
            assert_eq!(manager.accept(block, now), second);
            assert_eq!(manager.best, a_id);
            assert_eq!(manager.store.tips(), &tips);
            assert!(manager.store.get(id).is_none());
        }
        // The same block that was ahead of the clock, now within it: the clock was its only
        // fault, and it wasn't remembered.
        assert_eq!(manager.accept(early, NOW), Ok(Accepted::Stored));
    }

    #[test]
    fn a_block_with_insufficient_work_is_never_held_as_an_orphan() {
        let mut manager = ChainManager::new();
        let p = block(GENESIS_ID, 1, vec![]);
        let p_id = p.header.id();
        let o = unmined(header(p_id, 2, &[]), vec![]);
        let o_id = o.header.id();
        let first = manager.accept(Arc::clone(&o), NOW);
        assert_eq!(
            first,
            Err(ValidationError::Block(BlockError::InsufficientWork))
        );
        // Neither held nor remembered, so the resend is checked afresh.
        assert_eq!(manager.accept(o, NOW), first);

        assert_eq!(manager.accept(p, NOW), Ok(Accepted::Stored));
        assert!(manager.store.get(o_id).is_none());
        assert_eq!(manager.store.tips(), &HashSet::from([p_id]));
        assert_eq!(manager.best, p_id);
    }

    #[test]
    fn an_unmined_child_of_an_invalid_parent_is_not_remembered() {
        let mut manager = ChainManager::new();
        // Mined, at the wrong height, so it's remembered.
        let bad = block(GENESIS_ID, 2, vec![]);
        let bad_id = bad.header.id();
        let c = unmined(header(bad_id, 3, &[]), vec![]);
        let c_id = c.header.id();
        assert_eq!(
            manager.accept(bad, NOW),
            Err(ValidationError::Store(StoreError::BadHeight {
                height: 2,
                parent: 0,
            }))
        );
        assert!(manager.store.is_invalid(bad_id));

        let first = manager.accept(Arc::clone(&c), NOW);
        assert_eq!(
            first,
            Err(ValidationError::Block(BlockError::InsufficientWork))
        );
        assert_eq!(manager.accept(c, NOW), first);
        assert!(!manager.store.is_invalid(c_id));
        // The set is as it was: a real failure is still in it.
        assert!(manager.store.is_invalid(bad_id));
    }

    #[test]
    fn a_timestamp_must_be_after_the_median_of_the_last_median_blocks() {
        let mut manager = ChainManager::new();
        let g = GENESIS_HEADER.timestamp;
        // Heights 1 to 11 at g + 1 to g + 11: the window is these, genesis left out, and the
        // median is g + 6, five seconds below the parent.
        let tip = (1..=MEDIAN_BLOCKS as u64).fold(GENESIS_ID, |parent, height| {
            let b = block(parent, height, vec![]);
            assert_eq!(manager.accept(Arc::clone(&b), NOW), Ok(Accepted::Stored));
            b.header.id()
        });
        let at = |timestamp| {
            mine(
                BlockHeader {
                    timestamp,
                    ..header(tip, 12, &[])
                },
                vec![],
            )
        };
        assert_eq!(
            manager.accept(at(g + 6), NOW),
            Err(ValidationError::Block(
                BlockError::TimestampNotAfterMedian {
                    timestamp: g + 6,
                    median: g + 6,
                }
            ))
        );
        assert_eq!(manager.accept(at(g + 7), NOW), Ok(Accepted::Stored));
    }

    #[test]
    fn a_forged_body_arriving_first_does_not_shadow_the_honest_block() {
        let mut manager = ChainManager::new();
        let p = block(GENESIS_ID, 1, vec![]);
        let p_id = p.header.id();
        let x = block(p_id, 2, vec![post(A, 2 + TX_TTL, 1)]);
        let x_id = x.header.id();
        // x's header over a body it didn't commit to, so it has x's ID.
        let forged = Arc::new(Block {
            txs: vec![],
            ..(*x).clone()
        });
        let y = block(x_id, 3, vec![]);
        let y_id = y.header.id();

        assert_eq!(
            manager.accept(forged, NOW),
            Err(ValidationError::Block(BlockError::TxRootMismatch {
                header: x.header.tx_root,
                txs: merkle_root(&[]),
            }))
        );
        // Not dropped as seen: the forged copy was never held.
        assert_eq!(manager.accept(Arc::clone(&x), NOW), Ok(Accepted::Orphaned));
        assert_eq!(manager.accept(y, NOW), Ok(Accepted::Orphaned));
        assert_eq!(manager.accept(p, NOW), Ok(Accepted::Stored));
        assert!(manager.store.get(x_id).is_some());
        assert_eq!(manager.store.tips(), &HashSet::from([y_id]));
        assert_eq!(manager.best, y_id);
    }

    #[test]
    fn a_fork_is_dropped_exactly_when_its_fork_point_falls_below_the_horizon() {
        let mut manager = ChainManager::new();
        // Best at FINALITY_DEPTH + 1: the horizon is block 1.
        let b = extend(&mut manager, GENESIS_ID, 1..=FINALITY_DEPTH + 1);
        let tip = *b.last().unwrap();
        // A fork on block 1 that forks again, so the first tip's drop has to stop at x1 and the
        // second's has to walk through it.
        let x1 = sibling(b[0], 2, 0);
        let x1_id = x1.header.id();
        let fork = [x1, sibling(x1_id, 3, 0), sibling(x1_id, 3, 1)];
        let x: Vec<BlockId> = fork.iter().map(|block| block.header.id()).collect();
        for block in fork {
            assert_eq!(manager.accept(block, NOW), Ok(Accepted::Stored));
        }
        assert_eq!(manager.store.tips(), &HashSet::from([x[1], x[2], tip]));

        let next = extend(&mut manager, tip, FINALITY_DEPTH + 2..=FINALITY_DEPTH + 2)[0];
        assert_eq!(manager.store.tips(), &HashSet::from([next]));
        assert!(x.iter().all(|&id| manager.store.get(id).is_none()));
        assert_eq!(manager.store.get(b[0]).unwrap().children.as_slice(), [b[1]]);
    }

    #[test]
    fn a_fork_whose_tip_one_arrival_leaves_below_the_horizon_is_dropped() {
        let mut manager = ChainManager::new();
        let b = extend(&mut manager, GENESIS_ID, 1..=FINALITY_DEPTH + 1);
        // On block 1, the horizon, so the fork is live, with its tip at height 2.
        let x = sibling(b[0], 2, 0);
        assert_eq!(manager.accept(x, NOW), Ok(Accepted::Stored));
        let next = block(*b.last().unwrap(), FINALITY_DEPTH + 2, vec![]);
        let released = block(next.header.id(), FINALITY_DEPTH + 3, vec![]);
        let released_id = released.header.id();
        assert_eq!(manager.accept(released, NOW), Ok(Accepted::Orphaned));

        // The block after the best tip releases its child, so the horizon is at block 3 when the
        // fork is checked, past its tip. A block arriving alone lifts the horizon one block, which
        // can reach a live fork's tip but not pass it.
        assert_eq!(manager.accept(next, NOW), Ok(Accepted::Stored));
        assert_eq!(manager.store.tips(), &HashSet::from([released_id]));
    }

    #[test]
    fn a_block_on_a_parent_below_the_horizon_and_its_orphans_are_dropped_and_not_remembered() {
        let mut manager = ChainManager::new();
        // Best at FINALITY_DEPTH + 2: block 2 is at the horizon and block 1 just below it.
        let b = extend(&mut manager, GENESIS_ID, 1..=FINALITY_DEPTH + 2);
        // At the wrong height too, which would be remembered if the height were checked first.
        // See design §4.
        let x = block(b[0], 5, vec![]);
        let c = block(x.header.id(), 6, vec![]);
        assert_eq!(manager.accept(Arc::clone(&c), NOW), Ok(Accepted::Orphaned));

        assert_eq!(
            manager.accept(Arc::clone(&x), NOW),
            Ok(Accepted::BelowHorizon)
        );
        // Not remembered, or it would be already seen.
        assert_eq!(manager.accept(x, NOW), Ok(Accepted::BelowHorizon));
        // Neither marked invalid nor left in the pool, or it would be already seen.
        assert_eq!(manager.accept(c, NOW), Ok(Accepted::Orphaned));

        let at = sibling(b[1], 3, 0);
        assert_eq!(manager.accept(at, NOW), Ok(Accepted::Stored));
    }

    #[test]
    fn a_block_at_or_below_the_horizon_on_an_unknown_parent_is_dropped_with_its_orphans() {
        let mut manager = ChainManager::new();
        // States that keep only their own block, so pruning drops every block below the horizon,
        // as it drops the blocks more than R below it on a chain made through `accept`. Block 1
        // is then an old block of the best chain that pruning dropped, on a parent pruning
        // dropped too.
        let mut parent = GENESIS_ID;
        for height in 1..=FINALITY_DEPTH + 2 {
            let b = block(parent, height, vec![]);
            let mut state = ChainState::genesis();
            state.blocks = OrdMap::unit(height, Arc::clone(&b));
            parent = manager.on_new_valid_block(b, state);
        }
        // The last block is best, at FINALITY_DEPTH + 2, so the horizon is block 2.
        manager.prune();
        let old = block(GENESIS_ID, 1, vec![]);
        let at = block(BlockId(Hash([9; 32])), 2, vec![]);
        // One block above the horizon, so it is held, and on `at`, so it waits on it.
        let above = block(at.header.id(), 3, vec![]);
        assert_eq!(
            manager.accept(Arc::clone(&above), NOW - 1),
            Ok(Accepted::Orphaned)
        );
        // A full pool with `above` its oldest, so a resend that was held would push `above` out.
        for k in 10..10 + (MAX_ORPHANS - 1) as u8 {
            let filler = block(BlockId(Hash([k; 32])), 3, vec![]);
            assert_eq!(manager.accept(filler, NOW), Ok(Accepted::Orphaned), "{k}");
        }

        assert_eq!(
            manager.accept(Arc::clone(&old), NOW),
            Ok(Accepted::BelowHorizon)
        );
        // Neither held nor remembered, or it would be already seen.
        assert_eq!(manager.accept(old, NOW), Ok(Accepted::BelowHorizon));
        // Still held, so neither send was held, even for a moment.
        assert_eq!(
            manager.accept(Arc::clone(&above), NOW),
            Ok(Accepted::AlreadySeen)
        );

        assert_eq!(manager.accept(at, NOW), Ok(Accepted::BelowHorizon));
        // Taken out of the pool with the block it waited on, or it would be already seen.
        assert_eq!(manager.accept(above, NOW), Ok(Accepted::Orphaned));
    }

    #[test]
    fn the_fork_cap_drops_the_least_work_tip_and_the_highest_id_on_a_tie() {
        let mut manager = ChainManager::new();
        let a = block(GENESIS_ID, 1, vec![]);
        let light = sibling(GENESIS_ID, 1, 0);
        let s = tied_tips(a.header.id(), 2);
        let ids: Vec<BlockId> = s.iter().map(|block| block.header.id()).collect();
        let tips = |ids: &[BlockId]| ids.iter().copied().collect::<HashSet<_>>();
        // Not the highest ID of the 65, so a cap that looked at IDs before work would keep `light`
        // and drop a tied tip. If a fixture change breaks this, give `light` another number.
        assert!(light.header.id() < ids[MAX_TIPS]);

        // `light` is accepted before all of them, and the 64th block on `a` makes a 65th tip: the
        // one with the least work goes, whenever it arrived.
        for block in [a, light].into_iter().chain(s[1..].iter().cloned()) {
            assert_eq!(manager.accept(block, NOW), Ok(Accepted::Stored));
        }
        assert_eq!(manager.store.tips(), &tips(&ids[1..]));

        // A 65th tip with the same work as the rest and the lowest ID of them, accepted last: the
        // highest ID goes, though it arrived before.
        assert_eq!(manager.accept(Arc::clone(&s[0]), NOW), Ok(Accepted::Stored));
        assert_eq!(manager.store.tips(), &tips(&ids[..MAX_TIPS]));
    }

    #[test]
    fn dead_forks_are_dropped_before_the_fork_cap_counts_tips() {
        let mut manager = ChainManager::new();
        let b = extend(&mut manager, GENESIS_ID, 1..=FINALITY_DEPTH + 1);
        let (tip, two_under) = (*b.last().unwrap(), b[b.len() - 3]);
        // D, a fork on block 1 as tall as the best tip, and 62 children of the block two under
        // that tip, each with less work than D: 64 tips, so a cap that counted D would drop one of
        // those children, not D.
        let d = sibling(b[0], 2, 0);
        let d_id = d.header.id();
        assert_eq!(manager.accept(d, NOW), Ok(Accepted::Stored));
        extend(&mut manager, d_id, 3..=FINALITY_DEPTH + 1);
        let mut live: Vec<BlockId> = (1..MAX_TIPS as u64 - 1)
            .map(|k| {
                let child = sibling(two_under, FINALITY_DEPTH, k);
                let id = child.header.id();
                assert_eq!(manager.accept(child, NOW), Ok(Accepted::Stored));
                id
            })
            .collect();
        // Two children of the block after the best tip, released with it, so one prune finds D
        // dead beside 64 live tips.
        let next = block(tip, FINALITY_DEPTH + 2, vec![]);
        for k in 0..2 {
            let child = sibling(next.header.id(), FINALITY_DEPTH + 3, k);
            live.push(child.header.id());
            assert_eq!(manager.accept(child, NOW), Ok(Accepted::Orphaned));
        }

        assert_eq!(manager.accept(next, NOW), Ok(Accepted::Stored));
        let live: HashSet<BlockId> = live.into_iter().collect();
        assert_eq!(manager.store.tips(), &live);
    }

    #[test]
    fn an_arrival_and_the_orphan_it_releases_are_both_stored_before_pruning() {
        let mut manager = ChainManager::new();
        let mut tied = tied_tips(GENESIS_ID, 1);
        // A 65th tip tying the rest, with the highest ID of them, so the fork cap would drop it if
        // it ran before the orphan waiting on it was stored.
        let x = tied.pop().unwrap();
        for block in tied {
            assert_eq!(manager.accept(block, NOW), Ok(Accepted::Stored));
        }
        let c = block(x.header.id(), 2, vec![]);
        let c_id = c.header.id();
        assert_eq!(manager.accept(c, NOW), Ok(Accepted::Orphaned));

        assert_eq!(manager.accept(x, NOW), Ok(Accepted::Stored));
        assert_eq!(manager.best, c_id);
    }

    #[test]
    fn the_heavier_of_two_released_chains_wins_whichever_was_held_first() {
        // Empty blocks on `first`, each on the one before, up to height `top`.
        let chain = |first: Arc<Block>, top: u64| {
            let mut blocks = vec![first];
            for height in blocks[0].header.height + 1..=top {
                let parent = blocks.last().unwrap().header.id();
                blocks.push(block(parent, height, vec![]));
            }
            blocks
        };
        let main = chain(block(GENESIS_ID, 1, vec![]), 4);
        // S and T wait on block 4. S's tip puts the horizon at 10, above their fork point, and
        // T's alone would put it at 6, above S's first block, so pruning between the two chains
        // would let the one stored first drop the other.
        let s = chain(sibling(main[3].header.id(), 5, 0), FINALITY_DEPTH + 10);
        let t = chain(sibling(main[3].header.id(), 5, 1), FINALITY_DEPTH + 6);
        for (name, first, second) in [("S", &s, &t), ("T", &t, &s)] {
            let mut manager = ChainManager::new();
            for block in &main[..3] {
                assert_eq!(manager.accept(Arc::clone(block), NOW), Ok(Accepted::Stored));
            }
            for block in first.iter().chain(second) {
                let outcome = manager.accept(Arc::clone(block), NOW);
                assert_eq!(outcome, Ok(Accepted::Orphaned), "{name} held first");
            }

            let outcome = manager.accept(Arc::clone(&main[3]), NOW);
            assert_eq!(outcome, Ok(Accepted::Stored), "{name} held first");
            let s_tip = s.last().unwrap().header.id();
            assert_eq!(manager.best, s_tip, "{name} held first");
            assert!(
                t.iter()
                    .all(|block| manager.store.get(block.header.id()).is_none()),
                "{name} held first"
            );
        }
    }

    #[test]
    fn states_are_dropped_below_the_horizon_and_blocks_below_the_oldest_its_state_keeps() {
        let mut blocks = vec![genesis_block()];
        for height in 1..=4 + FINALITY_DEPTH {
            let parent = blocks.last().unwrap().header.id();
            blocks.push(block(parent, height, vec![]));
        }
        // States built by hand: one made by `apply_block` keeps every block until the chain is
        // R + 1 tall. Block 4's state has block 2 as its oldest block, as a state at height R + 2
        // has, and `prune` reads no other state.
        let mut states = vec![ChainState::genesis(); blocks.len()];
        states[4].blocks = OrdMap::unit(2, Arc::clone(&blocks[2]));
        let mut manager = ChainManager::new();
        for (block, state) in blocks.iter().zip(states).skip(1) {
            manager.on_new_valid_block(Arc::clone(block), state);
        }

        // The last block is best, FINALITY_DEPTH above block 4, so block 4 is at the horizon.
        manager.prune();
        let kept: Vec<_> = blocks[..5]
            .iter()
            .map(|block| manager.store.get(block.header.id()))
            .map(|node| node.map(|node| node.state.is_some()))
            .collect();
        // None is a dropped block, and Some(false) one kept without its state.
        assert_eq!(kept, [None, None, Some(false), Some(false), Some(true)]);
    }

    #[test]
    fn dead_forks_are_dropped_before_the_blocks_below_the_horizon() {
        let mut manager = ChainManager::new();
        // A dead fork on genesis, and a chain whose states keep only their own block, so pruning
        // drops genesis too: the fork has to go first, while its parent is still stored.
        let fork = manager.on_new_valid_block(sibling(GENESIS_ID, 1, 0), ChainState::genesis());
        let mut parent = GENESIS_ID;
        for height in 1..=FINALITY_DEPTH + 1 {
            let b = block(parent, height, vec![]);
            let mut state = ChainState::genesis();
            state.blocks = OrdMap::unit(height, Arc::clone(&b));
            parent = manager.on_new_valid_block(b, state);
        }

        // The last block is best, FINALITY_DEPTH above block 1, so block 1 is at the horizon.
        manager.prune();
        assert!(manager.store.get(fork).is_none());
    }
}
