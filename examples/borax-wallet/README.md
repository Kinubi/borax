# borax-wallet

A command-line wallet for Borax chains.

A wallet is a key and a connection to a node. It asks the node for account
state, signs transactions locally and submits them. It joins the network as
a client: it does not store the chain or validate blocks, and it trusts the
node it talks to for the balances it shows. The key stays on your machine.

## Trying it against a development node

Start a node in one terminal:

```sh
cargo run -p borax-runtime -- run --dev --validator
```

In another, create a wallet and look at it:

```sh
cargo run -p borax-wallet -- new
cargo run -p borax-wallet -- --dev balance
```

The new account is empty. On the development chain every coin starts with
the validator, whose key is public, so the wallet can sign as the validator
to fund the new account:

```sh
cargo run -p borax-wallet -- --dev --dev-validator transfer <your address> 5000
cargo run -p borax-wallet -- --dev balance
```

The balance changes once the next block is produced, a few seconds later.

## Commands

```
borax-wallet new                          create wallet.key and print its address
borax-wallet address                      print the address
borax-wallet status                       head, slot and finalized height of the node
borax-wallet balance [ADDRESS]            an account's balance, stake and nonce
borax-wallet transfer <TO> <AMOUNT>       send coins
borax-wallet stake <AMOUNT>               lock coins as validator stake
borax-wallet unstake <AMOUNT>             begin withdrawing stake
```

Options, accepted by every command:

| option | default | meaning |
|---|---|---|
| `--key FILE` | `wallet.key` | the key file |
| `--genesis FILE` | | the chain's genesis file |
| `--dev` | | use the built-in development chain instead |
| `--node ADDR` | `/ip4/127.0.0.1/tcp/4001` | libp2p address of the node |
| `--fee N` | `1` | on `transfer`, `stake` and `unstake`: paid to the block's proposer |

The wallet needs the genesis file for two things: its hash tells the node
which chain the wallet means, and its chain id goes into every signature so
that a transaction cannot be replayed on another chain.

## Becoming a validator

An account with at least `min_stake` (from the genesis file) at stake is a
validator from the next epoch on. To make a second node a validator:

```sh
# On the new node's machine: find its address.
borax-runtime address --data-dir data

# From an account that has coins: fund it.
borax-wallet --genesis genesis.json transfer <node address> 50000

# With the node's own key: stake.
borax-wallet --genesis genesis.json --key data/identity.key stake 20000

# Run the node as a validator.
borax-runtime run --genesis genesis.json --validator --peer <address of an existing node>
```

`unstake` starts a withdrawal. The amount stops counting as stake at once
and returns to the balance after `unstake_lock_epochs` epochs.

## Addresses and keys

An address is the account's public key: 33 bytes, shown as 66 hex
characters.

The key file holds the private key as hex and is created readable only by
you. It is not encrypted and there is no recovery phrase. Whoever has the
file has the account; if you lose it, the account is gone.

## Building on it

The crate is a library with a binary on top. `borax_wallet::Wallet` has the
operations above as async methods, and `src/main.rs` only parses arguments
and prints results. A different front end, such as a terminal UI, can use
the same type:

```rust,ignore
let mut wallet = Wallet::connect(identity, &genesis, node_address, timeout).await?;
let account = wallet.account(wallet.key()).await?;
let id = wallet.transfer(receiver, 100, 1).await?;
wallet.wait_for_nonce(account.nonce + 1, timeout).await?;
```
