# socialchain

A proof-of-work blockchain for short social posts and comments. Nodes gossip transactions and blocks, follow the chain with the most work, and expose the current posts and threads to an app.

Content is ephemeral: nodes drop each post, with its whole thread, `R` blocks (7 days) after it was posted. Anyone can still copy what they see while it's live. There are no coins, fees, or media.

- [docs/design.md](docs/design.md): how it works
- [docs/decisions.md](docs/decisions.md): what was decided and why

If the code and the docs disagree, fix whichever is wrong in the same PR.

## Run

```bash
cargo run
```

Starts a single node on a random local port. The node in `main.rs` and `network.rs` is still the prototype; Phase 2's two-node item replaces it.

## Roadmap

One branch and PR per item. Tick it when it merges.

**Phase 0: match the repo to the design**

- [x] Design docs
- [x] Create the `chain` module (no networking or disk access)
- [x] Replace `types.rs`, and the placeholder `State` and `MemPool` in `main.rs`, with the types in [design §3](docs/design.md#3-data)
- [x] Switch to SHA-256 and plain Ed25519 with strict verification
- [x] Cap encoding and decoding at `MAX_BLOCK_BYTES`, so a full-size block round-trips

**Phase 1: chain library**

- [x] Block store: insert blocks, track tips, total work, fork point. Test: in a random tree, `tips` is exactly the childless blocks, and the fork point of any two blocks is their lowest common ancestor.
- [x] `ChainState` and `apply_block` on a single chain, including dropping threads past `R`. Test: each validation rule on its own, including the `R` boundary.
- [x] `validate.rs`: the checks that need no state (design §4 steps 2, 5 and 6): PoW and size limits, the timestamp against the local clock and the median of recent blocks (the store checks the height), merkle root, tx format, body size and signatures. Test: each check on its own, including the body-size and timestamp boundaries; a known-answer vector pins the merkle root, and a tx signed for another genesis is rejected.
- [x] Fork choice and reorg. Test: in a random tree, the best tip has the most work of the tips the node tracks, and its state matches a replay along the best chain.
- [x] Orphans and invalid block IDs (design §4 steps 1, 3 and 4). Test: blocks arriving in any order end in the same tree and best tip as in order, as long as pruning drops none of them; the orphan pool drops past its 128-block, per-parent and age caps; a known-invalid block, and a child of one, is rejected without applying it.
- [x] Run `validate.rs`'s checks in `accept` (design §4 steps 2, 5 and 6): `check_header` before a block can be held as an orphan, `check_parent` with the parent chain's last `MEDIAN_BLOCKS` timestamps, `check_txs` before `apply_block`, remembering as invalid only what design §4 says. Test: a block failing each check is rejected by `accept`; a timestamp not after the median and a failing tx are remembered; a wrong difficulty, insufficient work, a timestamp ahead of the clock and a `tx_root` mismatch are not; a block with insufficient work is never held as an orphan.
- [x] Pruning. Test: a fork whose fork point is just below the horizon is dropped; one whose fork point is at the horizon survives.
- [x] Orphan pool: drop a block whose parent isn't stored and whose height is at or below the horizon, instead of holding it, and cap the pool at 128 blocks in place of 16 MB, oldest dropped first (design §4, §6). A block below the horizon can never be stored, and an old block of the best chain costs nothing to resend. 128 full blocks are the same 16 MB, so no full block loses room, and one arrival releases at most 128 blocks, where 16 MB holds 161,319 empty ones. Test: an old block of the best chain, resent, comes back `BelowHorizon` and leaves the pool unchanged; the pool holds 128 empty blocks and drops the oldest at the 129th.
- [x] On equal work, the tip with the lower block ID wins, in fork choice and the fork cap (design §1, §5, §6); `arrival` goes. Test: tied chains delivered in any order end on the same best tip.
- [x] Mempool and block building. Test: a built block always passes validation, even at the `R` and expiry boundaries, and fits in `MAX_BLOCK_BYTES`; a reorg puts disconnected txs back; under random orders of tx arrivals and blocks, including the same tx in both forks of a reorg, the mempool never holds a tx in the best tip's `seen_txs`; a tx arriving with `valid_until_height` at best + 1 or best + 1 + `TX_TTL` is kept, and one past either end is dropped.
- [ ] Read API. Test: `min_conf = 3` sees exactly the state two blocks below the tip, deletes included.

**Phase 2: two nodes talking**

- [ ] Permissioned miners: only miners in an approved set can make blocks ([decisions](docs/decisions.md#decided)). The miner proof is checked at step 2, before a block can be held as an orphan (design §4), so only approved miners can fill or flush the orphan pool. Test: a block from a miner outside the set is rejected and never held as an orphan, even with real work, and so is one whose proof of its miner fails; an honest orphan outlasts 128 mined orphans from outside the set.
- [ ] Two local nodes mine, gossip, post, comment, delete, and read
- [ ] Per-block difficulty retargeting from recent block times. Decide whether the finality horizon counts work or blocks: with work it never falls; with blocks it falls when the best tip moves to a shorter fork with as much work or more, and `prune` never rebuilds a state it dropped (design §1, §9). Test: in a simulation where hashrate jumps 10× up or down, block time is back within 10% of 30 s after one window of blocks; a block with any other difficulty is rejected and not remembered as invalid, and a header below a minimum difficulty is rejected before it can be held as an orphan; the best tip has the most work, not the greatest height.
- [ ] Measure fork rate and fork depth, and set `FINALITY_DEPTH` from them; log a dead fork with nearly the best chain's work (design §6). A partitioned fork's blocks at or below the horizon come back `BelowHorizon` (design §4 steps 3 and 4) and the rest wait as orphans, so `prune` never sees its work; count those drops and the orphans dropped with them.
- [ ] A node that joins late, or falls behind, syncs the last `R + FINALITY_DEPTH + 1` blocks: headers first, then bodies in height order, a window no wider than the orphan pool at a time, so syncing needs no bigger pool ([open question 6](docs/decisions.md#open)). An orphan whose parent is unknown starts a sync. Test: a node that missed one block ends with it and the blocks after it stored.

**Phase 3: app**

- [ ] `feed` and `thread` reads
- [ ] Likes: a `Like { target }` tx likes a post or comment, at most once per account per target, and `feed` and `thread` show each item's like count. A like needs its post within `R`, as a reply does, and is dropped with that thread. A deleted item can't be liked. Unlike is a `Delete` of the like, after which the account can like the item again. Test: a second like by the same account on the same target is rejected, and one after a `Delete` of the first is accepted; a like on a post created at height `p` applies at `p + R` and fails at `p + R + 1`; a like on a deleted item is rejected; a known-answer vector pins a `Like` tx's signed bytes.
- [x] Investigate the best way to do a UI and the client API it uses. Current idea: the node serves a web UI that signs txs through a WASM build of `chain`, over JSON-RPC. Compare it with the alternatives, including REST or another transport instead of JSON-RPC. Decided: JSON-RPC, with the web UI signing in JS through WebCrypto ([design §12](docs/design.md#12-client-api)).
- [ ] Investigate the security implications of the chosen API: abuse and resource exhaustion from public callers, requests from other sites in a browser, and which methods (mining, peers) must stay local-only
- [ ] CLI or small client. Make it a client of the node's API, not a caller of node internals, and have it sign txs itself so the node never holds user keys. Add a fixed-port option to the node, and split `chain` into its own library crate for the CLI to use. Then a web UI can come later as a second client of the same API.
- [ ] Allow list while the network is small: a node setting listing the keys whose txs the node relays and builds into blocks, so only people the operator added can post. It's node policy, not a consensus rule: a block with a tx from an unlisted key is still valid, so dropping the list later is a setting change, not a fork. Deletes are exempt, so a key taken off the list can still delete its posts, but only a delete of the key's own live post or comment, at most one waiting per target: a full mempool refuses arrivals (design §7), so deletes of nothing could keep everyone else's txs out. It gates new posts and takes nothing down; what's already posted ages out after `R` as usual. Remove it once the network can handle spam another way ([open question 2](docs/decisions.md#open)). Test: a tx from an unlisted key is dropped on arrival and skipped by block building, and a delete from one is kept when its target is that key's own live post or comment, and dropped on arrival when it isn't or when another delete of that target is waiting; a block that includes one is still accepted; with no list set, the same tx is kept.
- [ ] Block in the client: hide an account, or one post or comment, from the feed and threads. The list stays in the client next to the key, so no one else can tell, it costs no block space, and it outlasts `R`. Only your view changes; other people still see what you hid. A hidden comment shows as a marker, like a deleted one, so other people's replies under it keep their place. Taking an account off the network is the allow list's job. Test: a blocked account's posts and comments, and a hidden post or comment, don't show in the feed or a thread; others' replies under them still do; unblocking shows them again.
- [ ] Web UI, a second client of the same API, after the CLI's fixed port ([design §12](docs/design.md#12-client-api)). The node serves it on loopback or HTTPS, since browsers offer WebCrypto only there. It signs with WebCrypto Ed25519 and a JS encoder of the signed bytes, and keeps its key, which page scripts can't export, and its block list in the browser; a new key's seed is shown once, for backup and the CLI. Test: one known-answer vector per `TxPayload` variant, in a file the Rust tests and a plain `node` script both read, pins the signed bytes and `TxId` from both encoders, and a WebCrypto signature over them passes `verify_strict`; the browser's block filter passes the CLI's blocking cases.
- [ ] Restart cache: keep the in-memory blocks on disk so a restart doesn't resync

**Later, only if needed:**

- Faster block propagation, if forks are common: send the header and tx IDs only, since peers already have the txs in their mempool
- Invite-only signup, if spam calls for it ([open question 2](docs/decisions.md#open))
- Admin key storage, before the on-chain allow list: investigate where to keep its three keys, each in a separate place, so one lost or leaked key can neither sign nor lock the list; and a CI check that fails a PR committing a private key or seed.
- On-chain allow list, once every node must enforce it: `Allow` txs signed by a 2-of-3 threshold admin key, entries renewed within `R`, replacing the node setting. Restart from a new genesis. Member invites then build on it: an `Allow` is also valid when an allowed account signs it within its invite quota.
- Open mining once honest hashrate is large, leaning toward a RandomX variant ([open question 8](docs/decisions.md#open)). With RandomX, rate-limit and ban peers that send bad PoW, since a check costs about 10 to 20 ms instead of one SHA-256, and revisit the 2026-10-27 bad-PoW entry. Keep the block ID a SHA-256 of the header, so the already-seen check stays cheap; run `check_header`'s cheap compares (difficulty, clock, size) before the PoW hash; and reject a child of a known-invalid parent before checking its PoW, remembering it as invalid only once its work is verified.
- Lock-free reads, if profiling shows contention
- Remember which txs block building failed to apply on the best tip, if repeat builds show up in a profile: with a mempool full of txs no block takes, each build takes about 130 ms
- Compact likes, if they crowd posts out of blocks: a full block holds about 935 likes of 140 bytes, 64 of them signature. A miner groups likes by target and aggregates their signatures, so a like costs well under 140 bytes. Plain Ed25519 signatures don't combine, so this needs half-aggregation or a scheme such as BLS.

**Much later:**

- Earn invites by mining, capped so mining power doesn't turn into social power. Revisit the 2026-12-28 tie-break entry, since a reward makes holding back a lower-ID block pay.
- Ban the inviter too, once invites and bans exist: when a reader bans an account, the app also hides the account that invited it, so giving invites to spammers costs the inviter. A filter over the chain's reads; nodes still store and serve everything, so it isn't an operator takedown. To decide first: who bans (each reader, shared lists a reader follows, or a vote), whether the inviter is hidden on the first ban or only after several, and how the app keeps the invite link once the invite ages out past `R`. Test: after Carol bans Bob, whom Alice invited, Carol's feed and threads show nothing by Alice or Bob, while Dave's still show both.
- Drop mempool replies and deletes whose post has aged out past `R`, instead of keeping them until `valid_until_height`. Block building already leaves them out, so this only saves mempool space and build time.
- Score peers: give a resent known-invalid block its own error, `KnownInvalid`, instead of `AlreadySeen`, so the network layer can penalise the peer that sent it.
- Miner curation: a miner can veto mempool txs, one at a time or by author, and block building skips a vetoed tx as it skips one that fails. A veto is local: the tx stays valid, other miners can still include it, and the node accepts their blocks, so a veto delays a tx rather than keeping it off the chain. A client that runs its own node passes its blocked accounts to it as vetoes by author, so the more hashrate blocks an account, the longer its txs take to get in. Test: a built block never holds a vetoed tx, and a block from another miner that holds one is accepted.
- Trust network, after miner curation: a miner names peers it trusts and includes the txs they relay without reviewing them itself, while txs from other peers wait for its review. Trust replaces only the review: every tx still passes every check. Needs a key per peer, which Phase 2's peers don't have. Test: a tx first relayed by a trusted peer goes into the next built block without review, and the same tx from an untrusted peer waits.
- CI: a GitHub Actions workflow that runs `cargo fmt --check`, `cargo clippy` and `cargo test` on every PR. Free while the repo is public.

**Not planned:** keeping content past `R`, media.

## Open questions

See [decisions.md](docs/decisions.md#open).
