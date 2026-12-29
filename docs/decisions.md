# Decisions

Newest first. Add an entry in the PR that makes the decision. To reverse one, add a new entry instead of editing the old one.

## Decided

**2026-12-29: The mempool stops taking arrivals at 16 MB and drops nothing to make room; a reorg's txs go back in past that.**
Fills in design §7's "The pool is capped in bytes." 16 MB of encoded txs is 128 full blocks, the orphan pool's bound (2026-12-17), and more than the blocks a tx can wait for: the next `TX_TTL` + 1 = 121 carry at most 121 × 130,968 bytes of txs, 15.1 MB. Dropping the oldest tx to make room lost: 16 MB is 13,923 txs of the largest size, about half a second of signing on one core, so anyone could push every waiting tx out at will, and a tx the node had taken would vanish without its sender hearing. Refused, the sender knows at once and can send it again. The signature is checked last, so a tx a full mempool refuses costs a lookup. Txs a reorg puts back skip the cap, since refusing one would lose a tx the chain had already included: at most `FINALITY_DEPTH` = 24 blocks of them per arriving block, 3 MB. The cost: txs no block will take can fill it, since a delete of an unknown target passes every arrival check: 119,837 of them, about 2.6 s of signing, keep every other tx out until they expire, up to 121 blocks. Limiting spam is open question 2, and the roadmap's allow list refuses such deletes.

**2026-12-29: The mempool hears of a new best tip once per arriving block, before the prune.**
Changes design §5's sketch, which told it at every move of `best`. One arriving block can release orphans and move `best` several times (2026-12-17 pruning entry), and told at each move the mempool would take in the txs of a chain the arrival stored and then overtook, or not, by the order its orphans were held in. Told once, it compares the best tip before the arrival with the one after, so the order doesn't matter, and an arrival puts back at most `FINALITY_DEPTH` = 24 blocks of txs, 3 MB, where four tied 23-block chains released at once could put back 93 blocks, 11.6 MB. The txs go in ahead of the waiting ones, in chain order: a waiting reply may rely on one of them, and none of them relies on a waiting tx. The cost: a tx only in such an overtaken chain isn't held, so this node builds with it only if it also arrives on its own.

**2026-12-29: Block building remembers no failures, and builds on the best tip only.**
Reverses the cache half of the 2026-01 lazy-mempool entry, and design §7's map from a tx to the tips it failed on. Blocks are only built on the best tip (design §10), and the best tip never goes back to one it left (§5), so a failure recorded for any other tip would never be read. A flag per tx for the best tip lost too: it changes no block, only the time a second build on the same tip takes, and nothing calls the build yet. The cost: with a mempool full of txs no block takes, every build takes about 130 ms, where skipping them would take under 2 ms (one core, optimized). The roadmap keeps the flag under "Later, only if needed".

**2026-12-28: On equal work the tip with the lower block ID wins, in fork choice and the fork cap.**
Reverses the 2026-12-17 fork-cap entry, below, and design §1's tie for best, which both went by which tip was seen first. Which tip a node saw first is a fact about that node: when two miners find block 101, each node stays on the one it heard first, and nodes holding the same two blocks follow different tips until the next block lands, about 30 s at the target interval; inside one node, the order a batch of orphans was held in picked the best tip the same way. A block's ID is the same on every node, so with the lower ID winning, nodes that hold the same tips follow the same one, in whatever order the blocks arrived. Fork choice and the cap share one ranking, most work and then the lower ID, so the cap drops the highest ID among tied tips, the one that would lose the tie for best, and the best tip ranks first and is never dropped. The arrival number and the store's counter go, 8 bytes a stored block. Weighed: releasing orphans in the order held, the roadmap item this one replaced, which makes a released batch match the order it arrived in but leaves two nodes on different tips for those 30 s and keeps the number; and the lower ID in the cap alone, which leaves the cap's tie and the tie for best as two rules. The earlier entry called the lowest ID arbitrary: between two blocks it is, but it is the same pick on every node. The cost: the best tip can change with no more work behind the new one, so a miner can replace an honest block by matching it instead of beating it, by racing it or by holding back a block it knows has the lower ID. In a model where the miner races or holds back at every height, its block has the lower ID half the time, and under first-seen it loses every race, a miner with a tenth of the hashrate replaces about 1 honest block in 11, against about 1 in 55 under first-seen; dishonest miners together count as one share, and a majority beats any tie rule. This is low priority: a replaced block's txs are delayed about a block, not lost, design §9 has apps mark a post pending until it has 3 confirmations, and mining is permissioned through Phase 3 (2026-11-08), with no block rewards. If blocks ever earn a reward, revisit it.

**2026-12-17: The orphan pool holds 128 blocks, oldest dropped first, in place of 16 MB.**
Replaces the pool's byte cap (design §4) and bounds the release the pruning entry below measured. 128 full blocks are the same 16 MB (128 × 128 KB), so a pool of full blocks holds what it did, and one parent's 4 orphans are still 1/32 of it. Small blocks are what changes: 16 MB held 161,319 empty blocks of 104 bytes, and one arrival could release them all before the one `prune`, 0.7 to 0.9 s in a single `accept` and 160 to 480 MB above the pool. A release is now at most 128 blocks. Nothing is lost against a flood: step 2 doesn't check txs, so 128 mined blocks full of junk txs filled the 16 MB pool too, and flushing it takes 128 mined blocks either way. The cost: past 128 small orphans the oldest is dropped where 16 MB had room, as when a node catches up out of order; the roadmap's sync fetches a window no wider than the pool.

**2026-12-17: A block on an unknown parent is dropped, not held, when its height is at or below the horizon.**
Changes design §4 step 3, which held every block whose parent wasn't stored. A block is stored only on a parent that has a state, and as a block arrives only blocks from the horizon up have one, so a block at or below the horizon that isn't stored never will be. The best chain's old blocks are the ones anyone can send: pruning drops those more than `R` below the horizon, each still passes step 2 on work its miner paid for, and sent again it named a parent that was no longer stored, so it was held for up to 60 s. 128 of them would push every honest orphan out of a 128-block pool at no cost. It comes back `BelowHorizon`, like a block on a parent below the horizon, and isn't remembered: remembering it would let free resends push real IDs out of the 4,096-ID invalid set, as a header with too little work would. A block one above the horizon on a parent that isn't stored can't be stored either, since its parent would be on a block below the horizon; dropping it too, at `height <= horizon + 1`, was weighed and left out: it saves one height of orphans held for at most 60 s, and the item names the horizon. The cost: each resend is checked through step 2 again, about 0.5 ms of merkle root for a full block.

**2026-12-17: Pruning runs once per arrival, after the orphans it released are stored.**
Changes design §4 step 8 and §6, which pruned after every stored block. One arrival can release a batch of orphans, and pruning between them lets the order they were held in decide which chain is kept. With a 30-block chain S and a 26-block chain T waiting on one missing block, the chain stored first lifts the horizon past their fork point, so the other is dropped as it lands and can never be stored, even resent; with S held first that left the node on T, the chain with less work (reproduced on a prototype). Pruned once, after the batch, S is best and T is dropped, whichever was held first. Until that prune the node holds everything the arrival released, at most the orphan pool: 161,319 empty blocks of 104 bytes in 16 MB, about 120,000 of them tips at four to a parent, each with real work (about 112 core-hours for the pool at 2.5 s a block, paid once: until their fork point sinks below the horizon, the blocks `prune` dropped can be sent again for no new work). So `prune` can't count on 64 tips: it walks each tip's parents down to the horizon, at most `FINALITY_DEPTH` of them while every block has the same work, and sorts the tips once. The steps §6 sketched before, a fork-point search per tip and a scan for the weakest tip per dropped tip, took 10 s and 16 s on a 40,000-block release. The cost: storing and pruning 160,000 released blocks takes 0.7 to 0.9 s in one `accept`, 0.1 to 0.2 s of it `prune`, and peaks 160 to 480 MB above the pool, since every released state lives until the prune (one core, optimized, empty blocks). The roadmap's cap of 128 blocks on the pool will cut a release to 128 blocks.

**2026-12-17: The fork cap drops the tip seen last when work ties.**
Settles the tie the 2026-01 fork-cap entry leaves open. Design §1 gives ties for best to the tip seen first, so the last-seen tied tip would lose that tie anyway. Each stored block carries an arrival number from a counter in the store, and the cap sorts the tips once by work, then by that number. `tips` stays a `HashSet`, which adds and removes a tip in constant time however many there are; one arrival can release about 120,000 before the cap runs (entry above). A `Vec` of tips in arrival order needs no number, but every removal scans it: a 160,000-block release took 11 s that way, against 0.7 s. The lowest block ID as the tie-break is as deterministic but arbitrary, and `HashSet` order alone would make the node's tree depend on hashing. The cost: 8 bytes a stored block, and a counter in the store.

**2026-11-16: The client API is JSON-RPC, and the web UI signs with a JS encoder and WebCrypto Ed25519, not a WASM build of `chain`.**
Settles the Phase 3 UI investigation, replacing its idea of signing through WASM. `jsonrpsee` is already a dependency, and one trait gives the CLI a typed client; REST's stable URLs and HTTP caching buy little while the UI ships inside the node and reads change every 30 s block, and gRPC-web needs a protobuf copy of the tx types. In the browser, a WASM signer built from `chain`'s encoding and dalek is 25.8 KB gzipped (63 KB raw), against 0.5 KB for a JS encoder that gave byte-identical txs and `TxId`s for a post, a comment and a delete and matches `chain`'s `TxId` vector; WASM for the encoding alone, signing with WebCrypto, is still 13 KB plus a wasm32 build. Size is the lesser reason. A WebCrypto key can be stored where page scripts can't read it, so an injected script can sign while the page is open but can't take the key, where a seed in WASM or JS memory is lost for good to one such script; and the node needs no wasm32 build or npm. The node signing lost: it would hold every user's key, and the API would need sessions. If spam is ever limited with a memory-hard per-tx PoW (open question 2), that proof needs WASM, about 11 to 39 KB gzipped, beside the JS encoder. The cost: a second encoder, held to `chain`'s by a vector per tx type; the web UI works only on loopback or HTTPS (Ed25519 in WebCrypto needs Chrome 137 or later, Firefox or Safari 17); and whoever serves the UI's code can sign as its user.

**2026-11-08: Mining is permissioned through Phase 3.**
Settles open question 1 on its lean. With no block rewards, honest hashrate is a few users' machines, so an attacker renting cloud machines for an hour could out-mine the network, and SHA-256 runs far faster on a GPU, so one GPU could too. Only miners in an approved set can make blocks, so rented hashrate can't take part, and with fewer, known miners forks are rarer, so `FINALITY_DEPTH` and `MAX_TIPS` could be smaller. Open mining with a memory-hard PoW such as RandomX or Argon2 lost: it keeps CPUs competitive with GPUs, but small chains on memory-hard PoW, such as Bitcoin Gold on Equihash, were still 51%-attacked with rented hashrate. If mining opens once honest hashrate is large, its PoW is open question 8, leaning toward a RandomX variant with its own parameters, which would reverse the 2026-03-25 SHA-256 entry for the PoW hash. Stock RandomX would let Monero's hashrate, and the market that rents it, point at this chain at once; Argon2 makes checking a block cost a full hash, about 50 to 100 ms at 64 MB, against 10 to 20 ms in RandomX's 256 MB light mode. Desktops and laptops mine; phones don't, since one does about 1/30 to 1/100 of a desktop's RandomX hashrate and both app stores forbid mining on the device. A memory-hard check would also reopen the 2026-10-27 bad-PoW entry, which counts on checking the work costing one SHA-256. The cost: someone has to choose the miners, and the chain stops when none of them is online.

**2026-11-08: Blocking is a filter in the client, with no on-chain block.**
A user hides an account, or one post or comment, in their own client; the chain doesn't change, and taking someone off the network is the allow list's job. An on-chain `Block` tx was weighed: consensus would reject a blocked account's replies under the blocker's posts, so no one would see them, but the state would gain a block set per account, renewed within `R`, every block would be public, and the new tx type needs a new genesis. The cost: a blocked account can still reply under your posts, and everyone else sees those replies.

**2026-11-07: The merkle root is checked at step 2, before a block can be held as an orphan.**
Moves the root check from step 6 to step 2. The pool tells a held block from a new one by its header alone, and a header determines its body only once the root is checked, so with the root checked after the hold, a copy with an honest header over a forged body, sent first, is held in the honest block's place and the honest block is dropped as already seen; a fuzz test over random arrival orders, with a forged copy of a block sent before it, lost valid blocks that way in about half its runs, and in none with the root checked before the hold. Checking it on arrival costs about 0.5 ms of merkle root for a full block (114 signed posts, release) that a junk resend would otherwise have cost one lookup. A mismatch is still never remembered: honest ones exist (transport corruption, version skew, and a future compact relay, where one `TxId` can carry two valid signatures). Weighed: comparing bodies in the seen check, which holds two same-header orphans and has the second fail as a duplicate when the parent lands; replacing the held copy with the new one, which lets a forged copy evict the honest block instead; and running all of step 6 on arrival, about 4.3 ms of signature checks for the same block, 9× the root. The cost: every arriving block's root is computed before its parent is looked up, one that an unknown parent would otherwise have held unchecked included.

**2026-10-30: Under `cargo test`, `DIFFICULTY` is 2^4.**
Qualifies the 2026-10-25 difficulty entry's "tests never mine". `accept` now checks every block's work, and the manager's tests accept about 1,000 blocks, most in random trees; a debug build hashes at about 0.12 MH/s, so 2^22 is about 35 s a block and 2^4 about 0.13 ms, keeping the suite under a second. `validate`'s pinned header moves to the test value: 4 leading zero bits pass and 3 fall one short. Weighed: a seam in the manager so the tree tests skip the header check, which would leave `accept` itself tested on a few pre-mined blocks and hold test orphans with no work; and pre-mining fixtures at 2^22, about 2.5 s each offline and re-mined on any fixture change. The cost: every valid test block has the same work, so the manager's tests can't tell most work from greatest height until Phase 2's retarget varies it (the store's tests still do), and no test exercises the 2^22 value.

**2026-10-27: At most 4 orphans wait on one missing parent, that parent's oldest dropped first.**
Fills in design §4's "count per parent". An honest missing parent usually has one or two children waiting (a race at one height), so 4 leaves two spare, and one withheld parent holds at most 4 × 128 KB = 512 KB, 1/32 of the 16 MB pool. 3 and 8 were weighed: 3 leaves one spare for the same race, 8 lets one parent hold 1 MB for no honest gain. The cost: a fifth honest child of one parent is dropped and has to be fetched again.

**2026-10-27: The invalid set holds 4,096 block IDs, oldest dropped first.**
Fills in design §3's "capped". About 100 bytes per ID with its set and order entries, so about 400 KB. It only needs the bad blocks whose parent is above the finality horizon: step 4 drops a block whose parent is below it after a lookup. An attacker mines about f × 24 blocks per horizon window, f being their hashrate over the network's, so cycling 4,096 IDs through the set within a window takes about 170× the network's hashrate. Only blocks that passed step 2 are remembered (entry below), so every entry costs about 2.5 s of one core at today's difficulty. 65,536 IDs (about 6 MB) was weighed and would only save re-checks. The cost: past that, a resent bad block is checked again, steps 5 to 7.

**2026-10-27: A block with bad PoW is not remembered as invalid.**
Qualifies the 2026-10-25 timestamp entry's "a block with bad PoW is still remembered as invalid". A wrong difficulty is one compare, and checking the work is one SHA-256 of the header, the same hash the invalid-set lookup needs for the ID, so remembering such a block saves nothing; and since a header with bad PoW costs nothing to make, remembering them would let anyone push all 4,096 real entries out of the set for free. Keeping them was weighed: the set would then only stop casual resends.

**2026-10-25: `tx_root` is an RFC 6962-shaped merkle root over the txs' full encodings, signatures included.**
Without signatures in the leaves, a peer could swap a tx's signature under an unchanged `tx_root` and get an honest block remembered as invalid (design §11). No leaf is duplicated, so two tx lists can't share a root. The cost: an inclusion proof carries the whole tx.

**2026-10-25: A block's timestamp is at most 132 s past the local clock, and after the median of the last 11 blocks.**
132 s (2.2 min, provisional) is about four 30 s target intervals: room for ordinary clock skew, little room to skew Phase 2's retarget. The median of the last 11 timestamps ending at the parent bounds how far back a miner can push them. The clock check runs after PoW, so a block with bad PoW is still remembered as invalid. The caller passes the clock in; `chain` never reads one.

**2026-10-25: The fixed difficulty is `DIFFICULTY` = 2^22 until Phase 2's retarget.**
About 2.5 s a block on one core in release, so local nodes mine at a usable pace before the retarget, while a block still costs real work. Qualifies the 2026-03-01 "30 s blocks" entry until then: 30 s stays the target that `R`, `TX_TTL` and `FINALITY_DEPTH`'s durations assume. Tests never mine (a debug build hashes at about 0.08 MH/s): one header was mined offline and its nonce pinned.

**2026-10-25: A post or comment body is non-empty UTF-8 of at most `MAX_BODY_BYTES`, counted in bytes, not characters.**
Checked in step 6, so the state never sees a malformed body. Deletes have no body.

**2026-10-24: Accounts are forgotten: no account records, the key is the identity.**
Settles open question 4 on its lean. `seen_txs` with a `TX_TTL` expiry blocks replays, so a node rebuilds everything from the blocks within `R`. Invites, if adopted, will need renewing within `R`.

**2026-10-24: Replies to deleted posts and comments are allowed.**
Reverses the "replying to it is invalid" part of the 2026-03-25 comments entry. A reply needs its post within `R` and its `reply_to`, if set, in the same thread; a delete hides a body, it doesn't close a thread. Deletes still need a live target by the same author.

**2026-10-24: The state keeps an `Arc<Block>` for each of its last `R + 1` heights, and `apply_block` takes the whole block.**
Advancing reads the expiring blocks' txs and recomputes their IDs to drop posts, threads and `seen_txs` entries; the store holds the same blocks, so the pointers cost no extra memory, and the state needs no second index of what each block created.

**2026-10-24: The genesis block and its ID are compiled-in constants, and `Tx::id()` takes no argument.**
Every node must agree on them, like `R` and `MAX_BLOCK_BYTES`, and the ID starts every tx's signed bytes. The ID is a hard-coded constant pinned by a test. `BlockStore::new` keeps taking its root block as data. The cost: a second network, such as a test net, needs its own build.

**2026-10-24: `apply_tx` checks the tx height window, and the mempool uses the same check with the best height + 1.**
The window is what makes the `seen_txs` expiry safe, so it lives beside it; block building gets it through `apply_tx`. The upper bound applies on arrival too, so a tx that never expires can't fill the pool. The cost: a tx whose `valid_until_height` is more than `TX_TTL` ahead is rejected on arrival instead of held until it fits.

**2026-10-24: Arrival drops txs the best chain already includes.**
Qualifies the 2026-01 lazy-mempool entry. A tx whose ID is in the best tip's `seen_txs` can't go into a block on that chain, and a reorg away from its block puts it back, so it's dropped on arrival and not relayed. Replays of included txs are free to send, since honest authors signed them, so step 6 alone let anyone make every node hold up to `TX_TTL` blocks of dead txs. Other state checks still wait for block building.

**2026-10-24: Difficulty retargets every block from recent block times, built in Phase 2.**
`R` counts blocks, so posts live 7 days only while blocks average 30 s, and on a network of a few machines one miner leaving can cut hashrate to a tenth. A per-block rule (LWMA-style, weighting recent block times) corrects that within tens of blocks; a Bitcoin-style epoch would leave the rest of a 120-block epoch at 300 s blocks, up to about 10 hours. It's built with Phase 2's mining, when real block times can tune its window; until then difficulty stays fixed. Step 5 will require each block's difficulty to equal the rule's value, and the rule relies on step 2's future limit and step 5's median-time check to bound how far miners can skew timestamps. Settles the "if that matters" in the 2026-03-01 entry below.

**2026-10-23: The header carries a plain `difficulty: NonZeroU64` instead of compact `bits`, and `total_work` no longer saturates.**
Reverses the encoding and saturation parts of the `bits` entry below; the store still derives work from the header. A plain number needs no decoder and has none of compact bits' edge cases: no sign bit, no overflow, no non-canonical encodings, and zero can't be represented, so `work()` can't fail and the store has no bad-bits error. Work is the field itself, so `total_work` is a plain sum, and summing u64 work can't overflow a U256 short of 2^192 blocks, so it no longer saturates. A future per-block retarget rule can output a difficulty directly instead of rounding it to a 23-bit mantissa. The hash is read big-endian, so each 16× increase in difficulty requires about one more leading zero in its hex ID. The header grows from 92 to 96 bytes and still hashes in two SHA-256 blocks; a full 32-byte target would need a third. The cost: difficulty caps at 2^64 − 1 expected hashes per block, about 600 PH/s at 30 s blocks, far beyond what this chain will see.

**2026-10-23: `bits` is Bitcoin's compact target encoding, and the store computes work from it.**
Known values, such as Bitcoin's difficulty-1 `0x1d00ffff`, check the decoder. The store derives `total_work` from the header itself, so nothing outside it can hand it a wrong value, and a block whose `bits` don't decode to a target is rejected. `total_work` saturates instead of overflowing; only `bits` that step 2 rejects can get there.

**2026-10-23: `posts`, `comments` and `threads` are `OrdMap`s, and a thread is a range of keys.**
Measured with 5M random 32-byte keys: imbl's `HashMap` takes 173 B per entry, its `OrdMap` 65, std's `HashMap` 69. Lookups are slower (about 0.7 µs instead of 0.25), still small next to a signature check. A `Vector` of IDs allocates about 2 KB once it holds two, so `threads` keys each comment by `(post, position)` instead of keeping a `Vector` per post. With these types, folding finalized blocks into a plain mutable state would save almost no memory, so the state stays one snapshot per block.

**2026-10-22: `MAX_BLOCK_BYTES` is 131,072 bytes, checked when encoding as well as decoding.**
128 KB means 128 × 1024, like the 1,024-byte body cap. A block is the largest thing the codec handles, so it rejects anything bigger. bincode only checks its limit when decoding, so `serialize` checks too, and a node can't produce bytes its peers would reject.

**2026-03-25: `min_conf` picks which snapshot a read sees.**
A read with `min_conf = k` sees the best chain's state `k − 1` blocks below the tip. Posts, comments and deletes all follow that one rule, and nothing extra is stored per item. `k` is at most `FINALITY_DEPTH + 1`, since snapshots stop at the horizon. Refines the 2026-01 confirmation-depth entry below: depth is still computed when reading, but a read picks a snapshot instead of checking each item.

**2026-03-25: Comments nest, and authors can delete posts and comments.**
A comment names its root post and, optionally, the comment it replies to. `DeletePost` becomes `Delete` and works on both. A deleted item stays as a marker with no body, so replies to it keep their place; replying to it is invalid. A whole thread is dropped `R` blocks after its post. The chain cost is small: 33 more bytes per reply and one more lookup to validate it.

**2026-03-25: SHA-256 hashes and plain Ed25519, verified strictly.**
SHA-256 gives 32-byte IDs, so work fits in U256, and most CPUs accelerate it. Plain Ed25519 with `verify_strict` makes every node accept exactly the same signatures. The prototype's Ed25519ph is meant for messages too big to hash in one pass, and txs are small. Replaces the SHA-512 assumption.

**2026-03-25: Retention limits describe our node, not a guarantee.**
Anyone can copy content while nodes serve it, so `R` and deletes only mean honest nodes stop serving it. This qualifies "nodes can't choose to keep more" in the 2026-02-08 entry below.

**2026-03-02: `R` = 20,160 blocks (7 days). Replaces the 24 h entry below.**
Block interval and size cap stay at 30 s and 128 KB. Threads stay open for a week. Worst-case content in memory is ≈ 2.6 GB, and a new node may need to download that much to sync, so this targets a desktop or small VPS rather than any machine. A deleted post's body stays on nodes for up to 7 days.

**2026-03-01: 30 s blocks, 128 KB max block size, `R` = 2,880 blocks (24 h).**
A post is pending after about 30 s and settled (3 confirmations) after about 90 s. Capacity is roughly 320 posts per block, or about 10 posts/s. Worst-case content in memory is `R` × 128 KB ≈ 370 MB, so any ordinary machine can run a node.
`R` is a block count. With fixed difficulty, a change in hashrate changes how long posts actually live. If that matters, add difficulty retargeting.

**2026-02-27: One crate for now, with `chain` as a module.**
`chain/` must not touch the network or disk, by convention. Split it into a library crate when a second binary (the Phase 3 CLI) needs it.

**2026-02-16: `FINALITY_DEPTH` is a protocol constant, 24 for now.**
It decides which chain a node will follow, so every node needs the same value. If nodes differed, a reorg deeper than one node's setting would split the network. The real value gets set from fork depths measured in Phase 2, and must be at least the largest `min_conf` any client uses.

**2026-02-08: Post bodies are stored in the transaction.**
`CreatePost { body }` and `CreateComment { parent, body }`, covered by the block's merkle root. Code reads bodies only through `Tx::body()`, so moving to hash-committed bodies later is a type change.
The cost: for `R` blocks, every node holds every body and can't drop one. Moving bodies off-chain later changes the tx format and means restarting from genesis.
Revisit this if content needs to live past `R`, if media is added, or if nodes need to take down content themselves. All three need bodies stored outside the tx, with only a hash on-chain.

**2026-02-08: Nothing is kept past `R`.**
Nodes keep the last `R + FINALITY_DEPTH` blocks in memory and drop the rest. There's no disk storage and nodes can't choose to keep more. This is what makes storing bodies on-chain acceptable. A restart cache on disk can come later; it doesn't change how long anything is kept.

**2026-02-08: Delete is an on-chain tombstone.**
`DeletePost { target }` is valid if the target is in this fork's state, within `R`, and signed by its author. It sets `deleted = true` and reads return no body. The bytes stay in the block until it ages out. Comments under a deleted post stay, so one user can't wipe out other people's replies. Reorgs need no special handling: a delete on the losing fork just isn't in the winner's state.

**2026-01: Comments and deletes can only target posts within `R` blocks.**
Validation never has to look past `R`, so memory is always enough to validate. Threads close after `R` blocks. The alternatives (a permanent index of post IDs, or a merkle accumulator) bring back unbounded state or per-tx proofs.

**2026-01: Fork choice uses total work, not chain length.**
They're the same with fixed difficulty, and total work stays correct if difficulty ever adjusts.

**2026-01: One immutable state snapshot per block, no undo.**
Snapshots share structure, so each one costs only what its block changed. A reorg switches which snapshot is current instead of rolling anything back. Snapshots below the finality horizon are dropped.

**2026-01: Confirmation depth is computed when reading, not stored.**
The library reports how deep a block is. The app decides how deep is enough by passing `min_conf`.

**2026-01: Forks are pruned when their branch point falls below the finality horizon.**
Also capped at `MAX_TIPS` live forks, dropping the lowest-work ones first. Fork length and distance from the tip were considered and rejected ([design §6](design.md#6-pruning)).

**2026-01: The mempool is shared across forks and checked lazily.**
Txs are checked against a fork's state only when building a block on it, and failures are cached per (tx, tip).

**2026-01: Start with a single mutex around the chain.**
Move to a single writer with lock-free reads only if profiling shows contention.

**2026-01: No balances or fees.**
Spam is handled by identity gating and/or per-tx PoW.

## Open

1. Settled: mining is permissioned through Phase 3 (2026-11-08, above).
2. How spam is limited: identity gating, per-tx PoW, or both. Leaning toward invite-only signup, with one invite per account per period, counted in blocks rather than wall-clock time. Leaning toward getting there in stages: the allow list as a node setting first, then an on-chain allow list edited by a 2-of-3 threshold admin key, then member invites on top of it, each a restart from a new genesis while the network is small.
3. Max post body size. Provisionally 1,024 bytes, about 1,000 characters of English text or 250 emoji. At that size a full block holds about 120 posts.
4. Settled: accounts are forgotten (2026-10-24, above).
5. Recovering from a fork deeper than `FINALITY_DEPTH`. A split longer than 12 minutes (a partition, or a miner that kept mining offline) leaves nodes on different chains for good. Options include an operator command to switch forks, and miners pausing when they have no peers.
6. How a new node finds the real chain without blocks back to genesis: keep every header (about 100 MB a year, no content), or ship checkpoints.
7. How the app and network get updated, including which settings can change without restarting the network. A restart is acceptable but should be rare.
8. Which PoW if mining opens. Leaning toward a RandomX variant (2026-11-08, above). SHA-256 on GPUs stays in the running if enough honest people with good GPUs mine to outweigh what an attacker can rent. RandomX wins if many ordinary users mine, but botnets favor it and rarely have GPUs, so measure how many people actually mine before choosing.

## Assumptions

Single-process node, plain Ed25519 signatures verified strictly, SHA-256 hashes, bincode 2 with fixed-width ints for everything hashed or signed, no light clients.
