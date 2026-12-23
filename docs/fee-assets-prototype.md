# Fee assets

This local network lets a wallet with only FUEL fund and sign a Script transaction. The signed `FeeAsset` policy selects a Change output. Its asset pays the gas charge and tip. Successful and reverted scripts return the unspent balance to that output. A validator gets each asset's inclusion price from the block's trailing Mint transactions.

## Run it

Cargo fetches the pinned [Fuel VM implementation](https://github.com/FuelLabs/fuel-vm/pull/1029). Install the `wasm32-unknown-unknown` Rust target for the node build. Run these commands from `fuel-core`.

```sh
cargo test -p fuel-core --lib mixed_fee_assets_replay_and_refund
cargo test -p fuel-core-tests --test integration_tests assemble_and_submit_with_only_fee_asset_coins
```

The first test produces one block containing an ETH payment, a successful FUEL payment and a reverted FUEL payment. It checks the change outputs and Mint amounts, then replays the block against an independent database initialized with the same coins. The second starts a local node with a funded test wallet, asks GraphQL for a quote, assembles and signs a payment, submits it and compares the finalized fee with the wallet's balance change.

Set `FUEL_ALWAYS_USE_WASM=1` when running the second command to exercise the embedded WebAssembly executor. The integration test `da_compression_restores_both_mint_pointers_and_block_id` checks the same block-ID property after a two-Mint DA round trip.

For your own local network on STF 36 or later, set `FUEL_ASSET_ID` to the network's canonical FUEL ID, run `fuel-core run --enable-fee-assets --fee-asset-rate "${FUEL_ASSET_ID}=5"` and fund the signing address with that asset. Repeat `--fee-asset-rate` for additional assets. Here, 5 means five atomic units of the fee asset per atomic unit of the base asset. The test fixture uses a synthetic asset ID. With on-demand block production, produce one positive-base-price block to publish the first quote.

After inclusion, both `SuccessStatus` and `FailureStatus` expose `totalFee`, the exact amount charged including the tip, in the smallest units of `feeAssetId`. Wallets display it with that asset's decimals and symbol. Without a `FeeAsset` policy the denomination is the chain's base asset.

Preconfirmation `totalFee` uses the same units. Read the asset from the Change output selected by the signed transaction’s `FeeAsset` policy. If the transaction is unavailable, wait for the finalized `feeAssetId` before displaying the fee.

Producer and follower RPCs with `--enable-fee-assets` expose rates published on chain once STF 36 is active. With the flag off, `feeAssetQuotes` returns an empty list. The two rate fields are the fee asset gas price and base gas price from the most recent positive-base-price Mint pair. Their quotient is the last published exchange rate, with the asset price rounded up. To estimate fees, use `gasPrice` instead. A producer calculates it from its current unrounded rate, which can be newer than the published one.

```graphql
{
  estimateGasPrice(blockHorizon: "1") { gasPrice }
  feeAssetQuotes(blockHorizon: "1") { assetId rateNumerator rateDenominator gasPrice announcementHeight }
}
```

## Testnet producer settings

Roll out the binary with `--enable-fee-assets` omitted. Local admission then accepts only implicit base-asset fees, and the producer creates a single base-asset Mint even with rates configured. Peer block validation and mandatory L1 inclusion always follow the active STF. Upgrade block readers before the first producer opts in on STF 36. If the network's L1 contract can relay signed transactions carrying `FeeAsset`, upgrade readers before activating STF 36. To serve quotes from a follower, run it with `--poa-instant=false --enable-fee-assets`. An RPC also needs `--enable-fee-assets` to accept these transactions, as does every sentry that relays them to an opted-in producer. A node without the flag rejects them and doesn't relay them.

Pass the following JSON file to `fuel-core run --enable-fee-assets --fee-asset-price-feed <path>` to price canonical testnet FUEL using the O2 testnet proxy. The base asset comes from the chain's consensus parameters. The feed IDs below are the testnet faucet markets with live records. The key in `assets` is the canonical token the wallet spends.

```json
{
  "contract_id": "0x7ab771b983bec88a0f7296f55d67e033cdfd40d114fe0f26f3bf1534cfbabf35",
  "base": { "feed_asset_id": "0xd2ccde1c40aa576196b1f868671d60dc59d604c2e463ac483686d14ccd4b38c8", "decimals": 9 },
  "assets": {
    "0x324d0c35a4299ef88138a656d5272c5a3a9ccde2630ae055dacaf9d13443d53b": {
      "feed_asset_id": "0x43eebd58e837c2e8fa94f1b2db1268175c551b5b1bf41a59fafc4f2c69ab7dc2",
      "decimals": 9
    }
  }
}
```

The defaults are `margin_bps = 2500`, `threshold_bps = 500` and `max_age_secs = 300`. The producer reads both sides of the market in one local dry run. A first rate or a change above the threshold schedules a Mint, including in an otherwise empty block. Stale data holds the last published rate. A follower recovers rates from imported blocks and needs no feed settings. A quote's announcement height lets the wallet check when that asset was last priced on chain. A producer withdrawal has no explicit on-chain signal in this design.

## Decisions to revisit

| Draft rules | Candidate change and tradeoff |
| --- | --- |
| V2 | The output index retains its word encoding. Narrowing it to `u8` saves zero wire bytes and restricts which output a wallet can select. Transaction validation checks the index against the available outputs. |
| §3.2, fee asset lookup | A program checks the FeeAsset policy bit. If set, it reads the Change output index with `GTF PolicyFeeAsset` and the asset ID with `GTF OutputCoinAssetId`. Otherwise it reads `GM BaseAssetId`. |
| P3–P7, G2 | A Mint records an inclusion price. A zero base price makes its exchange rate unrecoverable. A block with no FUEL payments also gives a follower no signal that the producer stopped accepting FUEL. Consider an explicit announcement with an exact rate and expiry or withdrawal, and keep historical settlement prices in Mints. Independent per-asset gas prices would still need a rule for comparing tips and valuing block revenue. |
| T3, T4, block revenue | For fractional rates, specify rounding for prices and tip comparisons. The gas-price service values each asset's Mint at the block's prices, rounding down in base units. The importer metric values each transaction fee separately, so rounding can give it a different total. Both assign zero base value to an asset with zero gas price and clamp overflow to `u64::MAX`. |
| B1, B9 | Each additional Mint consumes a transaction index and encoded bytes, including an announcement for an unused asset. The producer conservatively reserves an index per configured asset. Reserving only on first use could reclaim capacity in full blocks. Specify whether supplemental Mint bytes count toward the existing chargeable-transaction byte limit. |
