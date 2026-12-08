[workspace]
# Use the new resolver to prevent dev-deps and build-deps from enabling debugging or test features in production.
members = [
    "benches",
    "bin/chaos-test",
    "bin/e2e-test-client",
    "bin/fuel-core",
    "bin/fuel-core-client",
    "bin/keygen",
    "crates/chain-config",
    "crates/client",
    "crates/compression",
    "crates/database",
    "crates/fuel-core",
    "crates/fuel-gas-price-algorithm",
    "crates/keygen",
    "crates/metrics",
    "crates/provider",
    "crates/services",
    "crates/services/block_aggregator_api",
    "crates/services/compression",
    "crates/services/consensus_module",
    "crates/services/consensus_module/bft",
    "crates/services/consensus_module/poa",
    "crates/services/executor",
    "crates/services/gas_price_service",
    "crates/services/importer",
    "crates/services/p2p",
    "crates/services/parallel-executor",
    "crates/services/producer",
    "crates/services/relayer",
    "crates/services/shared-sequencer",
    "crates/services/sync",
    "crates/services/tx_status_manager",
    "crates/services/txpool_v2",
    "crates/services/upgradable-executor",
    "crates/services/upgradable-executor/wasm-executor",
    "crates/storage",
    "crates/syscall",
    "crates/trace",
    "crates/types",
    "tests",
    "xtask",
]
resolver = "2"

exclude = ["version-compatibility"]

[workspace.package]
authors = ["Fuel Labs <contact@fuel.sh>"]
categories = ["concurrency", "cryptography::cryptocurrencies", "emulators"]
edition = "2024"
homepage = "https://fuel.network/"
keywords = ["blockchain", "cryptocurrencies", "fuel-vm", "vm"]
license = "BUSL-1.1"
repository = "https://github.com/FuelLabs/fuel-core"
rust-version = "1.95.0"
version = "0.48.5"

[workspace.dependencies]

# Common dependencies
alloy-consensus = { version = "1.7", default-features = false }
alloy-json-rpc = { version = "1.7", default-features = false }
alloy-primitives = { version = "1.5", default-features = false }
alloy-provider = { version = "1.7", default-features = false, features = ["reqwest", "reqwest-rustls-tls"] }
alloy-rpc-client = { version = "1.7", default-features = false, features = ["reqwest"] }
alloy-rpc-types-eth = "1.7"
alloy-sol-types = "1.5"
alloy-transport = { version = "1.7", default-features = false }
alloy-transport-http = { version = "1.7", default-features = false, features = ["reqwest", "reqwest-rustls-tls"] }
anyhow = "1.0"
async-graphql = { version = "7.0.15", features = ["graphiql", "tracing"], default-features = false }
async-graphql-value = { version = "7.0.15" }
async-trait = "0.1"

# Fuel dependencies
aws-config = { version = "1.11.0", features = ["behavior-version-latest"] }
aws-sdk-kms = { version = "1.116.0", default-features = false, features = ["default-https-client", "rt-tokio"] }
aws-sdk-s3 = { version = "1.143.0", default-features = false, features = ["default-https-client", "http-1x", "rt-tokio", "sigv4a"] }
axum = "0.8"
bytes = "1.5.0"
clap = "4.4"
cynic = { version = "=3.12.0", features = ["http-reqwest"] }
derive_more = { version = "2", features = ["full"] }
ed25519 = { version = "2.2.3", default-features = false }
ed25519-dalek = { version = "2.1.1", default-features = false }
educe = { version = "0.6", default-features = false, features = ["Eq", "PartialEq", "Hash", "Debug"] }
enum-iterator = "2"
enum_dispatch = "0.3.13"
flate2 = "1.1.5"
fuel-core = { version = "0.48.5", path = "./crates/fuel-core", default-features = false }
fuel-core-bin = { version = "0.48.5", path = "./bin/fuel-core" }
# Workspace members
fuel-core-block-aggregator-api = { version = "0.48.5", path = "./crates/services/block_aggregator_api" }
fuel-core-chain-config = { version = "0.48.5", path = "./crates/chain-config", default-features = false }
fuel-core-client = { version = "0.48.5", path = "./crates/client" }
fuel-core-compression = { version = "0.48.5", path = "./crates/compression" }
fuel-core-compression-service = { version = "0.48.5", path = "./crates/services/compression" }
fuel-core-consensus-module = { version = "0.48.5", path = "./crates/services/consensus_module" }
fuel-core-database = { version = "0.48.5", path = "./crates/database" }
fuel-core-executor = { version = "0.48.5", path = "./crates/services/executor", default-features = false }
fuel-core-gas-price-service = { version = "0.48.5", path = "crates/services/gas_price_service" }
fuel-core-importer = { version = "0.48.5", path = "./crates/services/importer" }
fuel-core-keygen = { version = "0.48.5", path = "./crates/keygen" }
fuel-core-metrics = { version = "0.48.5", path = "./crates/metrics" }
fuel-core-p2p = { version = "0.48.5", path = "./crates/services/p2p" }
fuel-core-parallel-executor = { version = "0.48.5", path = "./crates/services/parallel-executor" }
fuel-core-poa = { version = "0.48.5", path = "./crates/services/consensus_module/poa" }
fuel-core-producer = { version = "0.48.5", path = "./crates/services/producer" }
fuel-core-protobuf = { version = "0.5.0" }
fuel-core-provider = { version = "0.48.5", path = "./crates/provider" }
fuel-core-relayer = { version = "0.48.5", path = "./crates/services/relayer" }
fuel-core-services = { version = "0.48.5", path = "./crates/services" }
fuel-core-shared-sequencer = { version = "0.48.5", path = "crates/services/shared-sequencer" }
fuel-core-storage = { version = "0.48.5", path = "./crates/storage", default-features = false }
fuel-core-sync = { version = "0.48.5", path = "./crates/services/sync" }
fuel-core-syscall = { version = "0.48.5", path = "./crates/syscall", default-features = false }
fuel-core-trace = { version = "0.48.5", path = "./crates/trace" }
fuel-core-tx-status-manager = { version = "0.48.5", path = "./crates/services/tx_status_manager" }
fuel-core-txpool = { version = "0.48.5", path = "./crates/services/txpool_v2" }
fuel-core-types = { version = "0.48.5", path = "./crates/types", default-features = false }
fuel-core-upgradable-executor = { version = "0.48.5", path = "./crates/services/upgradable-executor" }
fuel-core-wasm-executor = { version = "0.48.5", path = "./crates/services/upgradable-executor/wasm-executor", default-features = false }
fuel-gas-price-algorithm = { version = "0.48.5", path = "crates/fuel-gas-price-algorithm" }
fuel-vm-private = { version = "0.66.5", package = "fuel-vm", default-features = false }
futures = "0.3"
hex = { version = "0.4", features = ["serde"] }
hyper = { version = "1.7", features = ["http1", "http2", "server"] }
impl-tools = "0.11"
indicatif = { version = "0.18", default-features = false }
insta = "1.8"
itertools = { version = "0.14", default-features = false }
mockall = "0.14"
num-rational = "0.4.2"
num_enum = "0.7"
once_cell = "1.16"
parking_lot = "0.12"
parquet = { version = "58", default-features = false }
paste = "1.0"
pin-project-lite = "0.2"
postcard = "1.0"
pretty_assertions = "1.4.0"
primitive-types = { version = "0.12", default-features = false }
prometheus-client = "0.23"
proptest = "1.1"
prost = "0.14.1"
rand = "0.8"
rayon = "1.10.0"
# enable cookie store to support L7 sticky sessions
reqwest = { version = "0.13", default-features = false, features = ["rustls", "cookies", "json"] }
serde = "1.0"
serde_json = { version = "1.0", default-features = false, features = ["alloc"] }
serde_with = { version = "3.4", default-features = false }
sha2 = { version = "0.10", default-features = false }
strum = { version = "0.28" }
strum_macros = "0.28"
tempfile = "3.4"
test-case = "3.3"
test-strategy = "0.4"
thiserror = "2.0.12"
tikv-jemallocator = "0.5"
tokio = { version = "1.27", default-features = false }
tokio-rayon = "2.1.0"
tokio-stream = "0.1"
tokio-util = { version = "0.7", default-features = false }
tonic = "0.14.2"
tracing = "0.1"
tracing-attributes = "0.1"
tracing-subscriber = "0.3"
url = "2.2"

[profile.release]
codegen-units = 1
lto = "fat"
# The difference in performance for "fat" and "thin" is small,
# but "thin" LTO is much faster to compile.
# If you play with benchmarks or flamegraphs, it is better to use "thin"
# To speedup iterations between compilation.
#lto = "thin"
panic = "unwind"
