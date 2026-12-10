# rust-proof-network

The network protocol of the rust-proof chain.

With default features this crate is `no_std + alloc` and contains only the
parts every participant has to agree on:

- `wire`: the requests a peer can make (`Status`, `Blocks`, `AnnounceBlock`,
  `AnnounceTransaction`, `Account`, `SubmitTransaction`) and their
  responses.
- `hello`: the handshake run once per connection. Each side proves it holds
  a chain key, binds that key to the identity the transport authenticated,
  and states which chain (by genesis hash) it is on and whether it is a
  full node or a client such as a wallet.
- `framing`: how a message is laid out on a byte stream: an unsigned varint
  length followed by the postcard encoding of the message.
- `driver`: the contract between a node and a transport. The node sends
  `NetworkCommand`s and receives `NetworkEvent`s over a pair of channels.
  Peers are identified by their chain key, never by a transport address, so
  the node does not know or care which transport a peer arrived on.

A transport is anything that performs the hello handshake on new
connections and then moves `wire` frames according to the `driver`
contract. `rust-proof-node` is written against that contract only.

## Protocol identifiers

| purpose | identifier |
|---|---|
| hello handshake | `/rust-proof/hello/1` |
| requests | `/rust-proof/req/1` |

## License

MIT or Apache-2.0, at your option.
