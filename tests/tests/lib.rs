#![allow(non_snake_case)]
#![deny(unused_must_use)]
#![deny(warnings)]

#[cfg(not(feature = "only-p2p"))]
mod assemble_tx;
#[cfg(not(feature = "only-p2p"))]
mod assets;
#[cfg(not(feature = "only-p2p"))]
mod balances;
#[cfg(not(feature = "only-p2p"))]
mod blob;
#[cfg(not(feature = "only-p2p"))]
mod blocks;
#[cfg(not(feature = "only-p2p"))]
mod chain;
#[cfg(not(feature = "only-p2p"))]
mod coin;
#[cfg(not(feature = "only-p2p"))]
mod coins;
#[cfg(not(feature = "only-p2p"))]
mod contract;
#[cfg(not(feature = "only-p2p"))]
mod da_compression;
#[cfg(not(feature = "only-p2p"))]
mod dap;
#[cfg(not(feature = "only-p2p"))]
mod debugger;
#[cfg(not(feature = "only-p2p"))]
mod dos;
#[cfg(not(feature = "only-p2p"))]
mod fee_collection_contract;
#[cfg(not(feature = "only-p2p"))]
mod fuel_client;
#[cfg(not(feature = "only-p2p"))]
mod gas_price;
#[cfg(not(feature = "only-p2p"))]
mod graphql_compression;
#[cfg(not(feature = "only-p2p"))]
mod graphql_extensions;
#[cfg(not(feature = "only-p2p"))]
mod health;
#[cfg(not(feature = "only-p2p"))]
mod helpers;
#[cfg(not(feature = "only-p2p"))]
mod history_retention;
#[cfg(feature = "leader_lock")]
#[cfg(not(feature = "not_leader_lock"))]
#[cfg(not(feature = "only-p2p"))]
mod leader_lock;
#[cfg(not(feature = "only-p2p"))]
mod local_node;
#[cfg(not(feature = "only-p2p"))]
mod messages;
#[cfg(not(feature = "only-p2p"))]
mod metrics;
#[cfg(not(feature = "only-p2p"))]
mod node_info;
#[cfg(not(feature = "only-p2p"))]
mod poa;
#[cfg(not(feature = "only-p2p"))]
mod preconfirmations;
#[cfg(not(feature = "only-p2p"))]
mod recovery;
#[cfg(not(feature = "only-p2p"))]
mod regenesis;
#[cfg(not(feature = "only-p2p"))]
mod relayer;
#[cfg(not(feature = "only-p2p"))]
mod required_fuel_block_height_extension;
#[cfg(feature = "rpc")]
#[cfg(feature = "local_rpc")]
#[cfg(not(feature = "only-p2p"))]
mod rpc;
#[cfg(feature = "rpc")]
#[cfg(not(feature = "local_rpc"))]
#[cfg(not(feature = "only-p2p"))]
mod rpc_s3;

#[cfg(not(feature = "only-p2p"))]
mod snapshot;
#[cfg(not(feature = "only-p2p"))]
mod state_rewind;
#[cfg(not(feature = "only-p2p"))]
mod storage;
#[cfg(not(feature = "only-p2p"))]
mod storage_read_replay;
#[cfg(not(feature = "only-p2p"))]
mod trigger_integration;
#[cfg(not(feature = "only-p2p"))]
mod tx;
#[cfg(not(feature = "only-p2p"))]
mod vm_storage;

#[cfg(feature = "only-p2p")]
mod preconfirmations_gossip;
#[cfg(feature = "only-p2p")]
mod sync;
#[cfg(feature = "only-p2p")]
mod tx_gossip;
#[cfg(feature = "only-p2p")]
mod tx_subscription;

#[cfg(feature = "only-p2p")]
mod peering;

#[cfg(feature = "aws-kms")]
mod aws_kms;

fuel_core_trace::enable_tracing!();
