# SubstrateTaskAuction

A [Substrate](https://www.substrate.io/) blockchain node built on the Substrate Node Template (`devhub/latest`) featuring a custom FRAME pallet (`pallet-task-auction`) for reverse-auction distributed task allocation with linear threshold pricing, escrowed deposits, and third-party dispute arbitration.

## Overview

In `pallet-task-auction`, a task owner creates an auction with an escrowed `bounty`, a `deposit`, a `terminal_block`, a designated `arbitrator`, and arbitrary task payload bytes (`data`). Bidders compete in a **reverse auction** by submitting strictly lower bids (governed by `MinBidRatio`).

At any block number `now`, the auction's base price ramps linearly from `0` at `initial_block` up to `bounty` at `terminal_block` (`Auction::get_base_price`):

- While `now < terminal_block`: `bounty * (now - initial_block) / (terminal_block - initial_block)`
- Once `now >= terminal_block`: `bounty`

An auction becomes **assigned** (`Auction::is_assigned`) whenever the current lowest (top) bid satisfies `top_bid <= get_base_price()`. This threshold can be crossed as block numbers advance, when a sufficiently low `bid` is submitted, or when `extend` raises `bounty` / changes `terminal_block`.

Both the owner (`bounty + deposit`) and the current top bidder (`deposit`) hold reserved funds via `ReservableCurrency`. If a bidder is outbid, their deposit is automatically unreserved.

### Auction Lifecycle

```mermaid
flowchart TD
    Start(("Start")) -->|"create"| Open["Open (unassigned)"]
    Open -->|"bid, extend, retract"| Open
    Open -->|"cancel (owner)"| Cancelled["Cancelled (removed)"]
    Open -->|"top_bid ≤ base_price"| Assigned["Assigned (top_bid ≤ base_price)"]
    Assigned -->|"retract (forfeits deposit)"| Open
    Assigned -->|"confirm (owner)"| Confirmed["Confirmed (removed)"]
    Assigned -->|"dispute (owner or bidder)"| Disputed["Disputed (in_dispute = true)"]
    Disputed -->|"retract (forfeits deposit, clears dispute)"| Open
    Disputed -->|"confirm (owner)"| Confirmed
    Disputed -->|"arbitrate (fulfilled: true / false)"| Arbitrated["Arbitrated (removed)"]
```

Notes from the current implementation in [`pallets/task_auction/src/lib.rs`](./pallets/task_auction/src/lib.rs):

- `retract` pops the top bid and walks backward through the bid stack until either no prior bid remains or a previous bidder can re-reserve `auction.deposit`. It clears `in_dispute` if set; if the promoted bid is still `<= get_base_price()`, the auction remains assigned.
- `confirm` checks `OwnerRequired` and `AuctionNotAssigned` but does not check `!auction.in_dispute`.
- `cancel` refunds the owner and top bidder; if a top bid exists with `price <= auction.bounty`, the owner forfeits `auction.deposit` to that bidder.
- `arbitrate` unreserves both deposits, transfers `price` from owner to bidder when `fulfilled` is `true`, and transfers `auction.deposit` from the losing party (`owner` if `fulfilled`, `bidder` otherwise) to `arbitrator`.

## Pallet API (`pallet-task-auction`)

Mounted in the runtime ([`runtime/src/lib.rs`](./runtime/src/lib.rs)) as `TaskAuction: pallet_task_auction`.

Key type aliases:

- `AccountIdOf<T> = <T as frame_system::Config>::AccountId`
- `BalanceOf<T> = <<T as Config>::Currency as Currency<AccountIdOf<T>>>::Balance`
- `Key<T> = (AccountIdOf<T>, <T as frame_system::Config>::Index)`

### `Config` Parameters

| Item | Trait Bound / Attribute | Runtime (`runtime/src/lib.rs`) | Test Mock (`mock.rs`) |
| --- | --- | --- | --- |
| `Event` | `From<Event<Self>> + IsType<<Self as frame_system::Config>::Event>` | `Event` | `Event` |
| `Currency` | `ReservableCurrency<Self::AccountId>` | `Balances` (`Balance = u128`, `ExistentialDeposit = 500`) | `Balances` (`Balance = u128`, `ExistentialDeposit = 500`) |
| `MinBounty` | `#[pallet::constant] Get<BalanceOf<Self>>` | `ExistentialDeposit` (`500`) | `ExistentialDeposit` (`500`) |
| `MinDeposit` | `#[pallet::constant] Get<BalanceOf<Self>>` | `ExistentialDeposit` (`500`) | `ExistentialDeposit` (`500`) |
| `MinBidRatio` | `#[pallet::constant] Get<u8>` | `250` (`prev_price * 250 > price * 255`) | `250` |
| `MaxDataSize` | `#[pallet::constant] Get<u32>` | `1024` bytes | `1024` bytes |

### Storage

| Storage Item | Getter | Type | Hasher(s) | Description |
| --- | --- | --- | --- | --- |
| `Auctions<T>` | `auctions` | `StorageMap<_, Twox64Concat, Key<T>, Auction<T>, OptionQuery>` | `Twox64Concat` | Active auctions keyed by `(owner, account_nonce)`. Deleted on `confirm`, `cancel`, or `arbitrate`. |
| `Bids<T>` | `bids` | `StorageDoubleMap<_, Twox64Concat, Key<T>, Twox64Concat, Key<T>, (Key<T>, BalanceOf<T>), OptionQuery>` | `Twox64Concat`, `Twox64Concat` | Per-auction linked stack of bids. `Key::<T>::default()` stores `(top_bid_key, top_price)`; each bid entry `bid_key = (bidder, prev_key.1 + 1)` stores `(prev_key, price)`. |

`Auction<T>` fields: `arbitrator: T::AccountId`, `bounty: BalanceOf<T>`, `deposit: BalanceOf<T>`, `initial_block: T::BlockNumber`, `terminal_block: T::BlockNumber`, `data: Vec<u8>`, `in_dispute: bool`.

### Extrinsics

All dispatchables require a signed origin (`ensure_signed`). Weights are currently placeholder constants (`10_000 + DbWeight`).

| Call | Arguments | Caller | Key Checks & Effects | Event |
| --- | --- | --- | --- | --- |
| `create` | `arbitrator: T::AccountId`, `bounty: BalanceOf<T>`, `deposit: BalanceOf<T>`, `terminal_block: T::BlockNumber`, `data: Vec<u8>` | Any account (owner) | Checks `bounty >= MinBounty`, `deposit >= MinDeposit`, `data.len() <= MaxDataSize`. Reserves `bounty + deposit` and stores auction under `(owner, account_nonce)`. | `Created` |
| `extend` | `auction_key: Key<T>`, `bounty: BalanceOf<T>`, `terminal_block: T::BlockNumber` | Owner | Auction must be unassigned and `bounty > auction.bounty + MinBounty`. Reserves `bounty - auction.bounty` and updates `bounty` and `terminal_block` (does not enforce that `terminal_block` increases). | `Extended` |
| `bid` | `auction_key: Key<T>`, `price: BalanceOf<T>` | Non-owner, non-arbitrator | If a prior bid exists, auction must be unassigned and `prev_price * MinBidRatio > price * 255`. The first bid may exceed `auction.bounty`. Unreserves the previous top bidder's deposit, reserves the new bidder's deposit, and pushes onto `Bids`. | `Bid` |
| `retract` | `auction_key: Key<T>` | Current top bidder | Unreserves deposit; transfers deposit to owner if assigned. Pops bids until empty or a prior bidder can re-reserve `deposit`, and clears `in_dispute` if set. | `Retracted` |
| `confirm` | `auction_key: Key<T>` | Owner | Requires an assigned top bid. Unreserves both deposits, transfers `price` from owner to bidder, and deletes auction and bids. | `Confirmed` |
| `cancel` | `auction_key: Key<T>` | Owner | Requires auction to be unassigned. Unreserves owner (and top bidder, if any); if a top bid exists with `price <= bounty`, transfers `deposit` from owner to bidder. Deletes auction and bids. | `Cancelled` |
| `dispute` | `auction_key: Key<T>` | Owner or top bidder | Requires assigned top bid and `!in_dispute`. Sets `in_dispute = true`. | `Disputed` |
| `arbitrate` | `auction_key: Key<T>`, `fulfilled: bool` | Arbitrator | Requires `in_dispute`. Unreserves both deposits; if `fulfilled`, transfers `price` from owner to bidder and owner pays `deposit` to arbitrator, otherwise bidder pays `deposit` to arbitrator. Deletes auction and bids. | `Arbitrated` |

### Events

| Event | Fields |
| --- | --- |
| `Created` | `auction_key: Key<T>`, `bounty: BalanceOf<T>`, `terminal_block: T::BlockNumber` |
| `Extended` | `auction_key: Key<T>`, `bounty: BalanceOf<T>`, `terminal_block: T::BlockNumber` |
| `Bid` | `auction_key: Key<T>`, `bid_key: Key<T>`, `price: BalanceOf<T>` |
| `Retracted` | `auction_key: Key<T>`, `bid_key: Key<T>`, `price: BalanceOf<T>` |
| `Confirmed` | `auction_key: Key<T>` |
| `Cancelled` | `auction_key: Key<T>` |
| `Disputed` | `auction_key: Key<T>` |
| `Arbitrated` | `auction_key: Key<T>`, `fulfilled: bool` |

### Errors

| Error | Description |
| --- | --- |
| `AuctionKeyNotFound` | No auction exists for the given `auction_key`. |
| `AuctionAssigned` | Action is disallowed once `top_bid <= get_base_price()` (`extend`, `bid`, `cancel`). |
| `AuctionNotAssigned` | Action requires an assigned top bid (`confirm`, `dispute`). |
| `AuctionDisputed` | Auction is already in dispute (`dispute`). |
| `AuctionNotDisputed` | Auction is not in dispute (`arbitrate`). |
| `MinBountyRequired` | `bounty < MinBounty` on `create`, or `bounty <= auction.bounty + MinBounty` on `extend`. |
| `MinDepositRequired` | `deposit < MinDeposit` on `create`. |
| `MinBidRatioRequired` | New bid does not satisfy `prev_price * MinBidRatio > price * 255`. |
| `MaxDataSizeExceeded` | `data.len() > MaxDataSize` on `create`. |
| `TopBidRequired` | Auction has no bids or caller is not the top bidder (`retract`). |
| `OwnerRequired` | Caller is not `auction_key.0` (`extend`, `confirm`, `cancel`). |
| `OriginProhibited` | Disallowed caller for the extrinsic (owner/arbitrator calling `bid`, non-party calling `dispute`, non-arbitrator calling `arbitrate`). |

## Requirements

- **Rust & Wasm target**: `rustup` with `stable` and `nightly` toolchains plus `wasm32-unknown-unknown` on `nightly`. See [`docs/rust-setup.md`](./docs/rust-setup.md) for OS-specific packages (Ubuntu/Debian, macOS, Arch Linux, Fedora/RHEL/CentOS), or run `./scripts/init.sh` to add the Wasm target.
- **Substrate version pin**: All Substrate crates in `node/Cargo.toml`, `runtime/Cargo.toml`, and `pallets/task_auction/Cargo.toml` are pinned to `https://github.com/paritytech/substrate.git` at tag `devhub/latest` (`4.0.0-dev` / `0.10.0-dev`, 2021-era). Building with modern Rust toolchains may require a matching historical nightly compiler.
- **Nix** (optional): [`shell.nix`](./shell.nix) pins `nixos-unstable` (`1fe6ed37fd9beb92afe90671c0c2a662a03463dd`) and Rust nightly `2021-09-14` with `wasm32-unknown-unknown`. [`.envrc`](./.envrc) supports `direnv allow` (with optional `lorri`).
- **Docker** (optional): [`docker-compose.yml`](./docker-compose.yml) uses `paritytech/ci-linux:974ba3ac-20201006` and exposes WebSocket RPC port `9944`.

## Build, Run & Testing

### Check & Build

```sh
# Fast check without building the Wasm runtime (from .github/workflows/check.yml)
SKIP_WASM_BUILD=1 cargo check --release

# Full release build (native node + Wasm runtime)
cargo build --release
```

> **Note on benchmarking:** `.github/workflows/check.yml` (currently configured for branch `master`) runs `pushd node && cargo check --features=runtime-benchmarks --release`. However, on `main`, [`pallets/task_auction/src/benchmarking.rs`](./pallets/task_auction/src/benchmarking.rs) still contains the unmodified Node Template stub (`do_something` / `Something::<T>`), which has not been updated for `pallet-task-auction`.

### Run a Local Development Node

The runtime uses Aura block authoring (`MILLISECS_PER_BLOCK = 500`, `SLOT_DURATION = 500`) and GRANDPA finality, with standard `SystemApi` and `TransactionPaymentApi` RPC extensions (no custom pallet RPCs).

```sh
# Build and launch a temporary single-node dev chain
cargo run --release -- --dev --tmp

# Or run the compiled binary directly
./target/release/substrate-task-auction --dev

# Persist chain state to a directory
./target/release/substrate-task-auction --dev --base-path ./my-chain-state/

# Purge dev chain state
./target/release/substrate-task-auction purge-chain --dev

# Debug logging and backtraces
RUST_BACKTRACE=1 ./target/release/substrate-task-auction -ldebug --dev

# Show CLI flags and subcommands
./target/release/substrate-task-auction --help
```

In [`node/src/chain_spec.rs`](./node/src/chain_spec.rs), the `dev` chain initializes `Alice` as the sole Aura/GRANDPA authority and sudo account, and endows `Alice`, `Bob`, `Alice//stash`, and `Bob//stash` with `1 << 60` units each. The default `local` chain configures `Alice` and `Bob` as authorities, `Alice` as sudo, and endows `Alice`–`Ferdie` plus their `//stash` accounts with `1 << 60` units each.

Connect with Polkadot-JS Apps at `https://polkadot.js.org/apps/#/explorer?rpc=ws://localhost:9944`.

### Run in Docker

```sh
# Build and run the dev node (exposes port 9944)
./scripts/docker_run.sh

# Run a custom command inside the container
./scripts/docker_run.sh cargo check
./scripts/docker_run.sh ./target/release/substrate-task-auction purge-chain --dev
```

### Unit Tests

Pallet unit tests in [`pallets/task_auction/src/tests.rs`](./pallets/task_auction/src/tests.rs) cover `create`, `extend`, `bid`, `retract`, `confirm`, `cancel`, `dispute_arbitrate`, and `dispute_arbitrate_veto`:

```sh
cargo test -p pallet-task-auction
```

## Project Structure

| Path | Description |
| --- | --- |
| [`node/`](./node) | Node binary crate (`substrate-task-auction`): CLI, Aura/GRANDPA service, genesis specs (`chain_spec.rs`), and standard RPC wiring (`rpc.rs`). |
| [`runtime/`](./runtime) | FRAME runtime crate (`substrate-task-auction-runtime`): integrates `TaskAuction: pallet_task_auction` with `spec_version: 100`, `SS58Prefix: 42`, and 500 ms block time. |
| [`pallets/task_auction/src/lib.rs`](./pallets/task_auction/src/lib.rs) | Core `pallet-task-auction` implementation (`Config`, storage, events, errors, 8 extrinsics, `Auction` helpers). |
| [`pallets/task_auction/src/mock.rs`](./pallets/task_auction/src/mock.rs) | Mock runtime used by pallet unit tests. |
| [`pallets/task_auction/src/tests.rs`](./pallets/task_auction/src/tests.rs) | Unit tests for all auction extrinsics and balance/storage transitions. |
| [`pallets/task_auction/src/benchmarking.rs`](./pallets/task_auction/src/benchmarking.rs) | Unmodified template benchmarking stub (`do_something` / `Something::<T>`). |
| [`docs/rust-setup.md`](./docs/rust-setup.md) | Platform-specific build dependency and `rustup` setup instructions. |
| [`scripts/`](./scripts) | `init.sh` (adds nightly Wasm target) and `docker_run.sh` (`docker-compose` wrapper). |
| [`docker-compose.yml`](./docker-compose.yml) | Container configuration using `paritytech/ci-linux:974ba3ac-20201006`. |
| [`shell.nix`](./shell.nix), [`.envrc`](./.envrc) | Pinned Nix development shell (`2021-09-14` nightly) and `direnv`/`lorri` configuration. |
| [`.github/workflows/check.yml`](./.github/workflows/check.yml) | GitHub Actions workflow checking release and `runtime-benchmarks` builds (targets `master`). |
| [`Cargo.toml`](./Cargo.toml), [`Cargo.lock`](./Cargo.lock) | Workspace definition (`node`, `pallets/task_auction`, `runtime`) and locked dependencies. |
| [`LICENSE`](./LICENSE) | The Unlicense. |

## Related Repositories

- [wzli/DecentralizedTaskAuction](https://github.com/wzli/DecentralizedTaskAuction)
- [wzli/DecentralizedPathAuction](https://github.com/wzli/DecentralizedPathAuction)

## License

This project is released under [The Unlicense](./LICENSE) (`http://unlicense.org`).
