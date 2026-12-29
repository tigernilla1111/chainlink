# Design

How a socialchain node works. The reasons behind these choices are in [decisions.md](decisions.md).

## 1. Overview

Terms used throughout:

- **Tip:** a block with no children yet. Each fork has one.
- **Best chain:** the chain ending at the tip with the most total work. On a tie, the tip with the lower ID (§5).
- **Fork point:** the last block two chains have in common.
- **Reorg:** switching the best chain to a different fork because it now has more work, or the same work and a lower tip ID. For example, two miners both find block 101, and the next block lands on the one this node wasn't following.
- **Finality horizon:** `best.height − FINALITY_DEPTH`. The node never reorgs to a fork whose fork point is below it.
- **`R`:** how many blocks a post and its thread live (§8).

How it fits together:

- Each block from the horizon up has its own snapshot of the state (posts, comments, threads). Snapshots share structure, so each one only costs what its block changed.
- A reorg changes which snapshot is current. Nothing is undone or replayed.
- Below the horizon, snapshots are dropped. Blocks are kept `R` further down, so a new node can rebuild the horizon's state from them.
- Bodies are inside transactions. A delete marks a post or comment as deleted; its bytes stay until the block is dropped.
- Validation only reads memory, never disk or the network.
- A read picks how many confirmations it needs (`min_conf`, §9).

```mermaid
flowchart LR
  old["Older blocks:<br/>dropped"] --> base["R blocks below the horizon:<br/>kept, no snapshots"] --> live["Horizon to tip:<br/>a snapshot per block, reorgs allowed"]
```

Protocol constants, which every node must agree on:

| Name | Value | Meaning |
|---|---|---|
| `DIFFICULTY` | 2^22 (4,194,304), fixed | Expected hashes per block; retargets every block from Phase 2 ([decisions](decisions.md)) |
| Block interval | 30 s | Target time between blocks, which `R`, `TX_TTL` and `FINALITY_DEPTH`'s durations assume; at the fixed difficulty the real interval is 2^22 / hashrate (about 2.5 s on one core) until Phase 2 retargets |
| `MAX_BLOCK_BYTES` | 128 KB (131,072 bytes) | Largest serialized block |
| `MAX_BODY_BYTES` | 1,024 bytes, provisional | Largest post or comment body, in UTF-8 bytes; a body is non-empty UTF-8 ([decisions](decisions.md#open)) |
| `R` | 20,160 blocks (7 days) | How long a post and its thread live |
| `TX_TTL` | 120 blocks (1 h), provisional | Longest a tx stays valid |
| `FINALITY_DEPTH` | 24 blocks (12 min), provisional | Deepest reorg a node will follow |
| `MAX_TIMESTAMP_AHEAD` | 132 s (2.2 min), provisional | How far past the local clock a block's timestamp may be |
| `MEDIAN_BLOCKS` | 11 | A block's timestamp must be after the median timestamp of this many blocks ending at its parent |
| Genesis block | Compiled in (`GENESIS_HEADER`) | The root of every chain, never validated; its ID starts every tx's signed bytes |

Node limits, which peers don't need to agree on: `MAX_TIPS` = 64 forks tracked at once, the mempool byte cap (§7), the orphan caps and the invalid set's cap (§4).

Key crates: `imbl` (persistent maps, so snapshots share structure) and `primitive-types` (U256 work). The node adds `tokio`, and `jsonrpsee` for its client API (§12).

## 2. Modules

```mermaid
flowchart TB
  subgraph outside["rest of the crate"]
    net["network"]
    miner["miner"]
    app["app / CLI"]
  end
  subgraph chain["chain (no I/O)"]
    view["view"]
    mgr["manager"]
    mempool["mempool"]
    store["store"]
    state["state"]
    validate["validate"]
    types["block, types, crypto, codec"]
  end
  net -->|blocks, txs| mgr
  miner -->|candidates, blocks| mgr
  app --> view
  view --> mgr
  view --> state
  mgr --> mempool
  mgr --> store
  mgr --> state
  mgr --> validate
  mempool --> types
  store --> types
  store --> state
  state --> types
  validate --> types
```

`chain` holds consensus and state and does no networking or disk access, which keeps it easy to test. Everything else sits outside it. Dependencies only point down.

```
src/
  main.rs
  network.rs        gossip and block sync
  miner.rs
  chain/
    mod.rs
    types.rs        BlockId, TxId, PostId, CommentId, AccountId
    crypto.rs       SHA-256, Ed25519 verification
    codec.rs        canonical bincode
    block.rs        BlockHeader, Block, Tx, TxPayload
    store.rs        BlockStore: block tree, per-block states, tips, orphans, invalid IDs
    state.rs        ChainState, apply_block
    validate.rs     checks that need no state (§4 steps 2, 5 and 6)
    manager.rs      ChainManager: fork choice, reorg, pruning, block building
    mempool.rs      pending txs
    view.rs         read API
```

Signing and key generation live with the app; `chain` only verifies.

## 3. Data

### IDs

All IDs are 32 bytes.

| ID | What it is |
|---|---|
| `BlockId` | SHA-256 of the serialized header |
| `TxId` | SHA-256 of the bytes the author signed |
| `PostId`, `CommentId` | The `TxId` of the tx that created it |
| `AccountId` | The author's Ed25519 public key |

### Blocks

```rust
pub struct BlockHeader {
    pub parent:     BlockId,
    pub height:     u64,
    pub timestamp:  u64,
    pub tx_root:    Hash,         // merkle root over txs' full encodings, signatures included
    pub difficulty: NonZeroU64,   // fixed for now
    pub nonce:      u64,
}

pub struct Block {
    pub header: BlockHeader,
    pub txs:    Vec<Tx>,
}

pub struct Tx {
    pub author:             AccountId,
    pub valid_until_height: u64,   // between the height of the block that includes it and TX_TTL above it
    pub payload:            TxPayload,
    pub signature:          Signature,
}

pub enum TxPayload {
    CreatePost    { body: Bytes },
    CreateComment { post: PostId, reply_to: Option<CommentId>, body: Bytes },
    Delete        { target: TxId },   // a post or a comment
}

impl Tx {
    /// The bytes the author signs: genesis ID, author, valid_until_height, payload.
    pub fn signed_bytes(&self) -> Vec<u8>;
    /// SHA-256 of signed_bytes.
    pub fn id(&self) -> TxId;
    /// height ≤ valid_until_height ≤ height + TX_TTL.
    pub fn in_window(&self, height: u64) -> bool;
    /// All body reads go through here, so bodies can move out of the tx later.
    pub fn body(&self) -> Option<&Bytes>;
}

pub struct BlockNode {
    pub id:         BlockId,
    pub block:      Arc<Block>,
    pub total_work: U256,                 // parent's total_work + this block's work
    pub children:   SmallVec<[BlockId; 2]>,
    pub state:      Option<ChainState>,   // None below the finality horizon
}
```

A block's work is its `difficulty`, and `total_work` is the plain sum along the chain. Fork choice looks at `total_work`, and at the tips' IDs only on a tie (§5). A header meets its difficulty when its hash, read as a big-endian number, is at most `U256::MAX / difficulty`, rounded down. `difficulty` is a `NonZeroU64`: a header whose difficulty bytes are zero doesn't decode.

Everything that gets hashed or signed is serialized with bincode 2 (little-endian, fixed-width ints, at most `MAX_BLOCK_BYTES`, no trailing bytes). Signed bytes start with the genesis block's ID, so a tx can't be replayed on another network. Nodes keep the decoded tx, not its bytes: IDs, signatures and the merkle root are all computed by re-serializing it, so the bytes it arrived in don't matter.

`tx_root` is the root of an RFC 6962-shaped merkle tree over the txs' full encodings, signatures included: leaf = SHA-256(0x00 ‖ tx), node = SHA-256(0x01 ‖ left ‖ right), a list of n > 1 txs splits at the largest power of two below n, and a block with no txs has SHA-256 of nothing. No leaf is duplicated, so two tx lists can't share a root.

### State

The chain keeps no account records: the key is the identity, and `seen_txs` with `TX_TTL` blocks replays, so nothing outlives `R` and a new node rebuilds everything from the blocks it gets ([decisions](decisions.md#decided)).

```rust
use imbl::{HashSet, OrdMap};

#[derive(Clone, Debug, PartialEq, Eq)]   // clone is cheap: shares structure with the original
pub struct ChainState {
    pub height:   u64,
    pub posts:    OrdMap<PostId, Arc<Post>>,
    pub comments: OrdMap<CommentId, Arc<Comment>>,
    pub threads:  OrdMap<(PostId, u32), CommentId>,   // (post, position in its thread)
    pub seen_txs: HashSet<TxId>,                      // txs that haven't expired yet
    pub blocks:   OrdMap<u64, Arc<Block>>,            // the last R + 1 blocks, by height (§8)
}

pub struct Post {
    pub author:  AccountId,
    pub height:  u64,
    pub body:    Bytes,   // empty once deleted
    pub deleted: bool,
}

pub struct Comment {
    pub author:   AccountId,
    pub height:   u64,
    pub post:     PostId,
    pub reply_to: Option<CommentId>,
    pub body:     Bytes,   // empty once deleted
    pub deleted:  bool,
}
```

The state after a block is the parent's state, cloned, with the block applied (§4). Two forks that share 10,000 posts store them once, and `Bytes` lets the state share the block's buffer, so a body isn't stored twice.

`threads` keys each comment by its post and its position in the thread, starting at 0. A post's comments are one range of keys, in posting order, and a new comment takes the position after the last. `posts`, `comments` and `threads` are `OrdMap`s because imbl's `HashMap` and `Vector` take far more memory at this size ([decisions](decisions.md#decided)).

`seen_txs` is how replays are blocked without account records: a tx whose ID is already in it is invalid. It's part of each snapshot, so it follows the fork. If block 99 included tx T and then loses a reorg, T can go into the winning fork, because that fork's state never saw it:

```mermaid
flowchart LR
  b98["98"] --> b99["99: includes T<br/>(loses the reorg)"]
  b98 --> n99["99′: no T"] --> n100["100′: includes T, valid"]
```

### Block store

```rust
pub struct BlockStore {
    nodes:         HashMap<BlockId, BlockNode>,
    tips:          HashSet<BlockId>,
    invalid:       HashSet<BlockId>,    // capped, oldest dropped first
    invalid_order: VecDeque<BlockId>,   // the same IDs oldest first, for the cap
    orphans:       HashMap<BlockId, Vec<(Arc<Block>, u64)>>,   // keyed by the missing parent; when each was held
}

pub struct ChainManager {
    store:   BlockStore,
    best:    BlockId,
    mempool: Mempool,
}
```

`find_fork_point` relies on the store having a single root: the block it was created with (genesis, whose total work is its own work) until pruning drops the blocks more than `R` below the horizon (§6), then the lowest block kept, which is on the best chain. Every other block is inserted under a stored parent at that parent's height + 1, so walking parents from any two stored blocks meets.

## 4. Accepting a block

Checks run cheapest first so bad blocks are rejected early, with one exception: the merkle root is checked before the parent lookups, so that a held orphan always carries the body its header commits to (§11).

| # | Check | Notes |
|---|---|---|
| 1 | Already seen? | Stored, held as an orphan or known-invalid → drop |
| 2 | Header on its own, body against it | `difficulty` equals the fixed difficulty and the header hash is at most `U256::MAX / difficulty` (§3), timestamp not too far ahead of the local clock (checked after PoW), size limits, then the txs' merkle root equals `tx_root` |
| 3 | Parent known? | No → drop if the block's height is at or below the horizon, else hold as orphan |
| 4 | Parent usable? | Invalid → mark invalid. Below the horizon → drop |
| 5 | Header vs parent | Height is parent + 1 (the store checks it before step 7, since `apply_block` asserts it), timestamp after the median of the last `MEDIAN_BLOCKS` timestamps ending at the parent (fewer near genesis); the median is `sorted[n / 2]`, the upper middle for an even count |
| 6 | Txs on their own | Format (a post or comment body is non-empty UTF-8), body size, signatures (`verify_strict`) |
| 7 | Txs against state | Applied in block order (below), each within its height window |
| 8 | Commit | Insert, update tips, fork choice. Telling the mempool (§5) and pruning (§6) wait until the orphans the block released are stored too |

At step 3 a block whose parent isn't stored is dropped, not held, when its own height is at or below the horizon, and it isn't remembered. It can never be stored: a block goes on a parent that has a state, and only blocks from the horizon up have one (§1). The best chain's old blocks are the usual case, and anyone can send them again at no cost: with the best tip at 20,190 the horizon is 20,166 and block 6 is the lowest kept (§6), so block 5, sent again, names a parent that isn't stored and is dropped, where held it would take one of the pool's 128 places for up to 60 s. On a parent the node has never seen, with the best tip at 26, a block at height 2 is dropped and one at height 3 is held. The height is tested only as a block arrives, when nothing has been stored since the last prune.

At step 4 a parent is below the horizon when it has no state, that is, when it was below the horizon at the last prune (§6), not when its height is below the horizon now: while one arrival's orphans are stored, the horizon can rise past a parent that keeps its state until the prune. For example, when block 4 releases §6's chains S and T and all of T is stored before S's second block, the horizon rises to 6, past S's first block at height 5, but that block keeps its state, so the rest of S is stored on it.

Only step 7 needs the parent's state. It also checks each tx's height window, `height ≤ valid_until_height ≤ height + TX_TTL` (`Tx::in_window`), because that bound is what lets `seen_txs` entries expire (§8); block building gets it through `apply_tx`, and the mempool runs the same check on arrival with the best height + 1 (§7).

**Applying a block.** Validation and block building share two steps: advancing the parent state one height, dropping what aged out (§8), then applying txs in order with `apply_tx`, so a tx can rely on an earlier one in the same block. `apply_block(parent, block)` does both for a received block, and a failing tx fails the block, naming the tx and the rule; block building skips a failing tx instead (§7). Each tx must:

- be within its height window;
- not be in `seen_txs`;
- for a reply, name a post in this state and, if `reply_to` is set, a comment in that post's thread (deleted or not);
- for a delete, name a post or comment in this state that isn't deleted, with `author` equal to the target's author (the signature itself is step 6).

A tx meets these checks, and the step 6 ones, at up to three moments: on arrival (§7), when a miner builds a block, and in each block that includes it:

![Which tx checks run on arrival, when building a block and when accepting one, and what a failure does at each](diagrams/tx-validation.svg)

**What gets remembered as invalid.** Only failures that follow from the header, or from txs that match its `tx_root`: a failed header-vs-parent check, or a tx breaking a rule. A body that doesn't match `tx_root` may be a peer's doing, and a timestamp ahead of the local clock may just be early, so those blocks can be tried again. A header with the wrong difficulty or too little work isn't remembered either: checking it again costs the one hash that looking up its ID would, and remembering it would let anyone push real entries out of the set for free. `tx_root` uses a merkle tree that never duplicates a leaf, so two different tx lists can't share a root, and its leaves cover the signatures, so a peer can't swap one under an unchanged root. The set holds 4,096 IDs, oldest dropped first ([decisions](decisions.md)).

**Orphans** (blocks whose parent hasn't arrived) are held keyed by the missing parent. When that parent is accepted, its orphans are processed, and theirs in turn; if it turns out invalid, they are marked invalid with it, since a child of an invalid block is invalid. If it is dropped at step 3 or 4, they are dropped with it and not remembered. For example, with the best tip at 26, a block on block 1 is dropped at step 4, and so is a block waiting on it. The pool is capped by count (128 blocks, 16 MB when all are full, [decisions](decisions.md)), count per parent (4, [decisions](decisions.md)) and age (60 s, checked as each block arrives, with the clock the caller passes), each dropping the oldest first, and step 2 makes every orphan carry real work and the body its header commits to, so a copy with a forged body can't take an honest block's place in the pool (§11).

## 5. Fork choice and reorg

```rust
fn on_new_valid_block(&mut self, block: Arc<Block>, state: ChainState) -> BlockId {
    // Computes its work, adds it to its parent's children and tips, and removes the parent from tips.
    let id = self.store.insert(block, state).expect("validated, so insert can't fail");

    // Switch on more work, or on the same work and a lower ID. A tip's rank never changes and
    // best only moves to a lower one, so the node never switches back to a tip it left.
    if self.rank(id) < self.rank(self.best) {
        self.best = id;
    }
    id
}

// Once per arrival, when the block and the orphans it released are stored, if best moved.
fn on_best_change(&mut self, old_best: BlockId) {
    let fork_point   = self.store.find_fork_point(old_best, self.best).expect("both are stored");
    let disconnected = self.store.path_between(fork_point, old_best);   // fork point excluded
    let state        = self.store.nodes[&self.best].state.as_ref().expect("kept from the horizon up");
    self.mempool.on_reorg(&disconnected, &state.seen_txs, state.height);
}

// A tip's place among the tips, the best lowest: most work, then the lower ID.
fn rank(&self, id: BlockId) -> (Reverse<U256>, BlockId) {
    (Reverse(self.work(id)), id)
}

// BlockStore. None if either ID isn't stored.
fn find_fork_point(&self, mut a: BlockId, mut b: BlockId) -> Option<BlockId> {
    let header = |id: BlockId| self.nodes.get(&id).map(|n| &n.block.header);
    while header(a)?.height > header(b)?.height { a = header(a)?.parent; }
    while header(b)?.height > header(a)?.height { b = header(b)?.parent; }
    while a != b { a = header(a)?.parent; b = header(b)?.parent; }
    Some(a)
}
```

On a tie the tip with the lower ID wins. IDs compare as big-endian numbers, as a header's hash does against its difficulty (§3), and a block has the same ID on every node, so nodes that hold the same tips follow the same one, in whatever order the blocks reached them. For example, two miners both find block 101, with IDs starting `000001` and `000002`: a node that stored `000002…` first switches to `000001…` when it arrives, a reorg with no more work behind it, and a node that stored `000001…` first stays on it.

The new tip's state was already built when its block was validated, so switching is just changing `best`. Txs from disconnected blocks go back into the mempool unless they have expired (§7) or the new best tip's `seen_txs` has them, since the same tx can be in both forks (§3), and txs in connected blocks leave it. A plain extension is the same call with nothing disconnected. The mempool is told once per arriving block, after the orphans it released are stored and before the prune (§6), with the best tip from before the arrival as the old one. So a chain the arrival stored and then overtook never reaches the mempool, whichever order its orphans were held in, and one arrival puts back at most `FINALITY_DEPTH` blocks' txs. For example, with the best tip at 30 and chains A (32 to 34) and B (32′ to 35′) waiting on block 31, its arrival ends with 35′ best and nothing disconnected, so A's txs aren't put in.

```mermaid
flowchart LR
  fp["98: fork point"]
  subgraph disc["disconnected"]
    o99["99"] --> o100["100: old best"]
  end
  subgraph conn["connected"]
    n99["99′"] --> n100["100′"] --> n101["101′: new best"]
  end
  fp --> o99
  fp --> n99
```

What happens to a tx that the old best included, depending on whether the new best has it too:

![A tx from a disconnected block returns to the mempool only if the new best chain lacks it](diagrams/reorg-tx-return.svg)

## 6. Pruning

Once an arriving block is stored, with every orphan it released (§4), `prune` does three things:

1. **Drops dead forks.** Switching to a fork replaces every best-chain block after its fork point. The node never replaces more than `FINALITY_DEPTH` blocks, so a fork whose fork point is below the horizon can never win, however long it grows.
2. **Caps the number of forks.** If more than `MAX_TIPS` remain, the ones with the least work go first, since they're the least likely to win. On a tie the one with the highest ID goes, since it would lose the tie for best (§5). For example, with 64 forks tracked, when a 65th arrives with the same work as the weakest, the highest ID among it and the weakest goes, and when a 65th arrives with more work, it stays and the highest ID of the weakest goes.
3. **Moves the finalized point up.** Snapshots below the horizon are dropped, and so are blocks more than `R` below it.

For example, with the best tip at 100 and `FINALITY_DEPTH` = 24, the horizon is 76:

```mermaid
flowchart LR
  subgraph final["Final: never replaced"]
    b70["70"] --> b76["71 … 76<br/>horizon"]
  end
  subgraph open["Can still be replaced"]
    b98["77 … 98"] --> b99["99"] --> b100["100<br/>best tip"]
    a99["A 99"] --> a100["A 100<br/>kept"]
  end
  b76 --> b98
  b98 --> a99
  b70 --> b71["B 71 … B 95<br/>dropped"]
  classDef dropped stroke-dasharray: 5 5
  class b71 dropped
```

| Fork | Fork point | Switching would replace | Kept? |
|---|---|---|---|
| A | 98 | 2 blocks (99–100) | Yes. A ties the best chain and has the higher tip ID, so one more block on A makes it best. |
| B | 70 | 30 blocks (71–100) | No. That's more than 24, so the node will never switch to B, even though B has 25 blocks since its fork point and A has only 2. |

Forks die as the chain grows. If A hasn't pulled ahead by the time the best tip reaches 123, the horizon passes 98 and A is dropped too.

`prune` runs once for an arrival and the orphans it released, not after each block. For example, blocks 1 to 3 are stored, block 4 is missing, and two chains wait on it as orphans: S, 30 blocks long, and T, 26. When block 4 arrives, all 57 blocks are stored, S's tip at height 34 is best and the horizon is 10, so T, whose fork point is block 4, is dropped. Until that `prune` the node holds everything the arrival released, which can be more than `MAX_TIPS` tips.

```rust
fn prune(&mut self) {
    let horizon = self.height(self.best).saturating_sub(FINALITY_DEPTH);
    // The best chain's block at the horizon: ancestor_at gives a block's ancestor at a height,
    // or the block itself if it is no higher.
    let at_horizon = self.ancestor_at(self.best, horizon);

    // 1. Dead forks: fork point below the horizon, so the chain misses at_horizon.
    let (mut live, dead): (Vec<_>, Vec<_>) = self.store.tips.iter()
        .partition(|&&t| self.ancestor_at(t, horizon) == at_horizon);

    // 2. Too many forks: keep the MAX_TIPS that rank first (§5).
    live.sort_by_cached_key(|&t| self.rank(t));   // best sorts first
    for tip in dead.into_iter().chain(live.into_iter().skip(MAX_TIPS)) {
        self.store.drop_branch(tip);
    }

    // 3. Drop snapshots below the horizon, and blocks more than R below it: the blocks below
    //    the oldest one the horizon's snapshot keeps (§8).
    let state = self.store.nodes[&at_horizon].state.as_ref().expect("kept from the horizon up");
    let (_, oldest) = state.blocks.get_min().expect("a state keeps its own block");
    self.store.advance_finalized(at_horizon, oldest.header.id());
}
```

`drop_branch` deletes a fork's blocks from its tip back to its fork point. When a fork has forked again, it stops at the first block another tip's chain passes through, so each tip takes only the blocks no other tip needs. A fork point is below the horizon exactly when the tip's chain misses the best chain's block at the horizon, so step 1 walks each tip's parents down to the horizon's height and compares the block there with the best chain's. `advance_finalized` drops the states below the best chain's block at the horizon and the blocks below the oldest one the horizon's state keeps (§8).

A dead fork with nearly as much work as the best chain is a warning sign, usually of a partition or a miner that kept mining offline. Log it; recovering from it is [open question 5](decisions.md#open).

## 7. Mempool

```rust
pub struct Mempool {
    txs:   VecDeque<MempoolEntry>,   // oldest first; a reorg's txs go in at the front
    ids:   HashSet<TxId>,            // the IDs in txs
    bytes: usize,                    // arrivals stop at MAX_MEMPOOL_BYTES
}

pub struct MempoolEntry {
    pub id:   TxId,
    pub size: usize,   // encoded length
    pub tx:   Tx,
}

fn build_candidate(&self) -> Vec<Tx> {
    let mut state = self.best_state().advanced();   // apply_block's first step
    let mut size = EMPTY_BLOCK_BYTES;               // the 96-byte header and the 8-byte tx count
    let mut out = Vec::new();
    for entry in self.mempool.iter() {              // oldest first
        if size + entry.size > MAX_BLOCK_BYTES {
            continue;
        }
        if state.apply_tx(&entry.tx).is_ok() {
            size += entry.size;
            out.push(entry.tx.clone());
        }
    }
    out
}
```

One mempool serves all forks. Apart from the arrival checks below, a tx is checked against a fork only when a block is built on it, which is always the best tip (§10). A tx that fails stays in the mempool and the next build tries it again.

Block building takes the pool oldest first. An arriving tx joins at the back, and a reorg's txs go in at the front, in the order their blocks had them: a waiting tx may rely on one of them, and none of them relies on a waiting tx. For example, post P is in block 99 and a reply to it is waiting when a reorg disconnects 99: P goes back ahead of the reply, so the next block can take both, where behind it the reply would fail on that build and wait a block.

On arrival the manager drops a tx, without storing or relaying it, if it doesn't encode within `MAX_BLOCK_BYTES` (§3), if its ID is already in the mempool, if its ID is in the best tip's `seen_txs`, if it is outside its height window (`in_window`) with the block height taken as the best tip's height + 1, if the pool has no room for it (below), or if it fails a step 6 check; the window's upper bound keeps a tx that never expires out of the pool. Each drop is an error that names its reason, so a submitter can tell a full pool from a bad tx. The checks run in that order: the size first, since taking the ID of a tx too big for a block fails, and step 6 last, so a replay, or a tx the pool has no room for, costs a lookup, not a signature check. A tx in the best tip's `seen_txs` can't go into any block built on that tip: its entry outlives the tx's `valid_until_height` (§8), and a reorg away from its block puts it back from the block itself (§5). So the mempool never holds a tx that is in the best tip's `seen_txs`. The other state checks wait for `build_candidate`, since a reply's post or a delete's target may still be in the mempool.

Each time the mempool is told of a new best tip (§5), `on_reorg` also drops the txs whose `valid_until_height` is at most the new best height, and puts no expired tx back, since no block on it can include them. Arrivals stop at 16 MB of encoded txs (`MAX_MEMPOOL_BYTES`, 128 full blocks, [decisions](decisions.md)): a tx that would take the pool past that is dropped, and nothing held is dropped to make room. For example, with 16,776,216 bytes held, a 1,000-byte tx is kept and fills the pool, and a 1,001-byte one is dropped. Txs a reorg puts back go in past the cap, at most `FINALITY_DEPTH` blocks of them per arriving block, 3 MB (§5), so a reorg never loses a tx for want of room. An app signing against tip `t` should set `valid_until_height` to at most `t + 1 + TX_TTL − m` for a small margin `m`, so nodes up to `m` blocks behind still accept the tx.

The whole life of a tx, from signing to being forgotten:

![A tx is signed, checked on arrival, held in the mempool, built into a block, and forgotten after TX_TTL blocks; its post lives R blocks](diagrams/tx-life.svg)

## 8. Retention and deletes

Replies and deletes can only target content whose post is within the last `R` blocks: a post created at height `p` can be replied to or deleted up to height `p + R`. So validation never needs anything older, and older content is dropped. When a state advances to height `h`, it drops the posts created in block `h − R − 1` with their whole threads, and the `seen_txs` entries from block `h − TX_TTL − 1`, by reading those blocks' txs. That's one block's worth of work, not a scan of everything stored. The state keeps an `Arc<Block>` for each of its last `R + 1` heights for this; the store holds the same blocks, so the pointers cost nothing extra.

A `seen_txs` entry only has to outlive the tx's `valid_until_height`, since a replay after that falls outside its height window (§4). For example, with `TX_TTL` = 120, a tx included in block 100 is valid until 220 at most:

```mermaid
flowchart LR
  inc["100: T included"] --> kept["101–220: a replay is<br/>rejected by seen_txs"] --> drop["221: T's entry dropped;<br/>a replay has expired"]
```

Nothing is stored on disk. A later restart cache would keep the blocks already in memory, so it won't keep anything longer. In the worst case those blocks hold about 2.6 GB ((`R` + `FINALITY_DEPTH` + 1) × 128 KB), plus per-item overhead in the state maps; measure it in Phase 1.

`Delete` is valid if the target is in this fork's state and not yet deleted, and the tx is signed by the target's author. It sets `deleted = true` and empties the body in the state. A deleted post or comment stays as a marker, so replies under it keep their place and one user can't wipe out other people's replies. A reply to a deleted item is allowed: a delete hides a body, it doesn't close the thread, which stays open until its post ages out.

```mermaid
flowchart TB
  post["Post"] --> c1["Comment"]
  post --> c2["Comment: deleted, kept as a marker"]
  c2 --> r1["Reply: stays"]
  c2 --> r2["New reply: allowed"]
```

- The body is still in the block until the block is dropped. Anyone who saw it can keep a copy; a delete only means honest nodes stop serving it.
- A delete on a fork that loses a reorg isn't in the winning state, so the content comes back with no extra code.

## 9. Reads

```rust
pub struct Snapshot { pub tip: BlockId, pub height: u64, pub state: ChainState }

impl ChainHandle {
    /// The best chain's state `min_conf − 1` blocks below the tip.
    /// `min_conf` is between 1 and `FINALITY_DEPTH + 1`.
    pub fn view(&self, min_conf: u32) -> Arc<Snapshot>;
}
```

A read with `min_conf = k` sees the state `k − 1` blocks below the best tip, so posts, comments and deletes all need `k` confirmations before it shows them. For example, Alice posts P in block 98 and deletes it in block 100, the tip: `view(3)` reads the state after block 98 and shows P, while `view(1)` reads the state after block 100, where P is deleted. A held snapshot never changes, so paging through a feed always sees one consistent state.

```mermaid
flowchart LR
  tx["Signed tx"] --> pool["Mempool"] --> c1["In a block:<br/>1 confirmation"] --> c3["3 confirmations"] --> fin["FINALITY_DEPTH + 1<br/>confirmations: final"] --> gone["After R blocks:<br/>dropped"]
```

A reorg here only makes a post briefly appear and disappear, so the app can use low values. A reasonable start: show `view(1)`, with anything not yet in `view(3)` marked as pending.

## 10. Concurrency

```rust
pub struct ChainHandle(Arc<Mutex<ChainManager>>);

impl ChainHandle {
    pub fn submit_block(&self, b: Arc<Block>, now: u64) -> Result<Accepted, ValidationError>;
    pub fn submit_tx(&self, tx: Tx) -> Result<(), ValidationError>;
    pub fn build_candidate(&self) -> Vec<Tx>;   // on the best tip
    pub fn view(&self, min_conf: u32) -> Arc<Snapshot>;
}
```

One mutex for now. If reads end up waiting on validation, move to one writer task that publishes snapshots through `ArcSwap`. Signature checks can run in parallel with `rayon` either way. If it moves to one writer, `submit_tx`'s arrival checks (§7) run in the writer, since they read the best tip's `seen_txs`.

## 11. Attacks

| Attack | Defence | When |
|---|---|---|
| Flood of orphans | Orphan pool caps; orphans must carry real PoW; a block arriving at or below the horizon on a parent that isn't stored is dropped, not held (§4) | Now |
| Resending invalid blocks | Remember invalid block IDs, capped | Now |
| Getting an honest block marked invalid | Remember only failures that follow from the header or its `tx_root`, whose leaves cover the signatures | Now |
| Forged body shadowing an honest block | Root checked before a block is held, so a held orphan carries the body its header commits to | Now |
| Many shallow forks | `MAX_TIPS` | Now |
| Deep reorg | `FINALITY_DEPTH` | Now |
| Huge posts | `MAX_BODY_BYTES` | Now |
| Filling the mempool | Step 6 checks and the height window before relay, byte cap, `TX_TTL` expiry | Now |
| Replaying included txs into mempools | Arrival drops txs in the best tip's `seen_txs` (§7) | Now |
| Spam | Identity gating and/or per-tx PoW | Open question 2 |
| Out-mining honest miners | Permissioned miners ([decisions](decisions.md#decided)) | Phase 2 |
| Invite farming | Rate limit by block height | With invites |

## 12. Client API

The node serves one client API, JSON-RPC 2.0 over HTTP POST with `jsonrpsee`, to the CLI and the web UI alike. Clients hold their own keys and sign their own txs; the node never holds a user's key ([decisions](decisions.md#decided)).

- `submit_tx` takes the tx's canonical encoding (§3) as hex and returns its `TxId`. The encoding has one form per value and no trailing bytes, so the node decodes it with the codec it uses for blocks, and there's no JSON shape of `Tx` to keep in step. The largest tx is 32 + 8 + (4 + 32 + 1 + 32 + 8 + 1,024) + 64 = 1,205 bytes, a comment with `reply_to` set and a full body, so 2,410 hex characters.
- Reads return JSON, with IDs and keys in hex and bodies as strings, since step 6 makes every body UTF-8.
- The CLI encodes and signs with `chain`. The web UI encodes the signed bytes in about 40 lines of JS and signs with the browser's WebCrypto Ed25519, so it runs no WASM. One known-answer vector per `TxPayload` variant, read by both the Rust tests and the JS, keeps the two encoders in step: `Like` and `Delete` would share a layout, so a wrong variant index would turn a like into a valid delete. The vectors pin signed bytes and `TxId`s and verify signatures rather than compare them, since Safari signs with a random nonce; the `TxId` leaves the signature out, so the tx is the same either way.
- Browsers offer WebCrypto only on loopback or HTTPS, and keep a page's stored key per scheme, host and port, so the node serves the web UI there on a fixed port. `jsonrpsee` answers only POST, so the UI's files come from an HTTP layer in front of it on the same listener.
- The web UI generates a key, shows its 32-byte seed once for backup and for the CLI, then stores a copy that page scripts can't export. A script running in the page can sign while it's open but can't take the key. Whoever serves the page's code can sign as its user, so a user trusts the node that serves the UI.

Which callers may reach which methods, and from which sites, is the security roadmap item's.
