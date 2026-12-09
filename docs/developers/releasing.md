# Releasing Fuel Core

This document describes the end-to-end process for cutting and publishing a new version of `fuel-core`, derived from the repository's CI workflows, executor version checks, and release history.

---

## 1. Release Types and Branching

Before starting, determine two axes for the release:

1. **Branching cadence**
   - **Standard release (from `master`)**: Used for regular minor and patch releases (e.g., `v0.48.0`–`v0.48.5`). Cut a release PR branch from `master` (e.g., `release/vX.Y.Z`) targeting `master`.
   - **Backport / hotfix patch release (from a `release/vX.Y.Z` branch)**: Used when `master` has moved on to a newer minor version and a patch is needed on an older series (e.g., `v0.47.1`–`v0.47.4`, `v0.41.7`–`v0.41.10`). Cherry-pick the fixes onto a `release/vX.Y.Z` branch and cut the release from that branch.

2. **Protocol scope**
   - **Off-chain-only release** (e.g., `v0.48.1`–`v0.48.4`): No changes to the state transition function (STF), `fuel-vm`, or on-chain consensus rules. Reuses the existing `LATEST_STATE_TRANSITION_VERSION`.
   - **STF / On-chain / FuelVM upgrade release** (e.g., `v0.48.0`, `v0.48.5`): Changes block execution semantics, `fuel-vm`, or WASM executor behavior. Increments `LATEST_STATE_TRANSITION_VERSION` by `1` and updates the bundled local-testnet chainspec and snapshot.
     > **Note:** Shipping a release with a bumped STF version only distributes the new native/WASM executor. Activating that STF version on live networks is a separate on-chain network upgrade.

---

## 2. Preparing the Release PR

Create a branch from the target base (typically `master`):

```bash
git checkout master && git pull
git checkout -b release/vX.Y.Z
```

### Step 2.1: Bump Workspace and Member Versions

In the root [`Cargo.toml`](../../Cargo.toml):

1. Update `[workspace.package]` `version = "X.Y.Z"`. All publishable workspace crates inherit this via `version = { workspace = true }`.
2. Update every workspace member entry under `[workspace.dependencies]` (`fuel-core`, `fuel-core-bin`, `fuel-core-block-aggregator-api`, ..., `fuel-gas-price-algorithm`) to `version = "X.Y.Z"`.

> **Unpublished crates:** `crates/trace`, `bin/e2e-test-client`, `bin/chaos-test`, `benches`, `benches/benches-outputs`, `tests`, `tests/test-helpers`, `xtask`, and `version-compatibility/forkless-upgrade` all set `publish = false`.

### Step 2.2: Update `Executor::CRATE_VERSIONS` (and STF Version if Needed)

The `version_check` test in [`crates/services/upgradable-executor/src/executor.rs`](../../crates/services/upgradable-executor/src/executor.rs) enforces these invariants:

- Every released crate version is listed in `Executor::CRATE_VERSIONS` using hyphens instead of dots (e.g., `"0-48-5"`) so automated version bumps do not accidentally overwrite prior entries.
- The last entry in `CRATE_VERSIONS` must match `CARGO_PKG_VERSION` and `LATEST_STATE_TRANSITION_VERSION`.
- STF integers in `CRATE_VERSIONS` must be unique and grow monotonically from `0` with no gaps.

Follow the branch that matches your release scope:

- **Off-chain-only release:**
  1. Leave `LATEST_STATE_TRANSITION_VERSION` unchanged in [`crates/types/src/blockchain/header.rs`](../../crates/types/src/blockchain/header.rs).
  2. In `CRATE_VERSIONS`, replace the previous off-chain entry's crate string with `"X-Y-Z"` mapped to `LATEST_STATE_TRANSITION_VERSION` (for example, `("0-48-3", LATEST_STATE_TRANSITION_VERSION)` became `("0-48-4", LATEST_STATE_TRANSITION_VERSION)`).

- **STF / On-chain upgrade release:**
  1. Increment `LATEST_STATE_TRANSITION_VERSION` by `1` in [`crates/types/src/blockchain/header.rs`](../../crates/types/src/blockchain/header.rs).
  2. In `CRATE_VERSIONS`, pin the previous release to its literal STF integer (e.g., `("0-48-4", 34),`) and append `("X-Y-Z", LATEST_STATE_TRANSITION_VERSION)`.
  3. Update `"genesis_state_transition_version"` in [`bin/fuel-core/chainspec/local-testnet/chain_config.json`](../../bin/fuel-core/chainspec/local-testnet/chain_config.json) (you can regenerate it via `OVERRIDE_CHAIN_CONFIGS=true cargo test -p fuel-core-tests --test integration_tests local_node` or `local_chainconfig_validity`) and update its snapshot in [`crates/chain-config/src/config/snapshots/fuel_core_chain_config__config__chain__tests__snapshot_local_testnet_config.snap`](../../crates/chain-config/src/config/snapshots/fuel_core_chain_config__config__chain__tests__snapshot_local_testnet_config.snap).

### Step 2.3: Refresh Lockfiles

1. Run `cargo check --workspace` so [`Cargo.lock`](../../Cargo.lock) records the new `X.Y.Z` workspace crate versions.
2. If third-party or FuelVM dependencies changed (or the compatibility baseline changed), also update [`version-compatibility/Cargo.lock`](../../version-compatibility/Cargo.lock) following [`version-compatibility/forkless-upgrade/README.md`](../../version-compatibility/forkless-upgrade/README.md). Keep unrelated pins intact.

### Step 2.4: Update `CHANGELOG.md` and `.changes/`

Normal PRs add `.changes/{breaking,added,changed,fixed,removed}/<PR_NUMBER>.md`. Release PRs do **not** add a `.changes/` entry for themselves, so the release PR **must** have the **`no changelog`** label for the CI `check-changelog` job to pass.

There are two supported ways to fold `.changes/` into [`CHANGELOG.md`](../../CHANGELOG.md):

- **Option A — Manual (used in `v0.48.3`, `v0.48.4`, `v0.48.5`):**
  1. Collect all `.changes/{breaking,added,changed,fixed,removed}/*.md` entries in that section order, sorted numerically by PR number.
  2. Insert `## [Version X.Y.Z]` directly below `## [Unreleased (see .changes folder)]` in `CHANGELOG.md`.
  3. Delete the processed `.changes/*/*.md` files (keep `.gitkeep` files).
  4. Apply the **`no changelog`** label on the PR (do **not** add `pr release`).

- **Option B — Automated via GitHub Actions (`.github/workflows/create_version.yml`, used in `v0.46.0`, `v0.47.4`, `v0.48.0`–`v0.48.2`):**
  1. Open the PR using the [bump version template](../../.github/PULL_REQUEST_TEMPLATE/bump_version.md) with `## Version X.Y.Z` in the PR body (must match `## Version \K[0-9]+\.[0-9]+\.[0-9]+`).
  2. Apply **both** the **`no changelog`** and **`pr release`** labels.
  3. Labeling the PR with `pr release` triggers `.github/workflows/create_version.yml`, which gathers `.changes/*/*.md`, rewrites the PR description, updates `CHANGELOG.md`, deletes `.changes/*/*.md`, and pushes a `Generate changelog for v.X.Y.Z` commit to the PR branch.

### Step 2.5: Local Verification Before Opening/Merging the PR

Run formatting with the exact CI nightly from [`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) (`RUST_VERSION_FMT`, currently `nightly-2025-09-28`):

```bash
cargo +nightly-2025-09-28 fmt --all
cargo +nightly-2025-09-28 fmt --all -- --check
```

Then verify workspace hygiene and release-sensitive suites:

```bash
cargo sort -w --check
./.github/workflows/scripts/verify_openssl.sh
cargo test -p fuel-core-upgradable-executor version_check
cargo test -p fuel-core-upgradable-executor --features wasm-executor
FUEL_ALWAYS_USE_WASM=true cargo test -p fuel-core --lib executor --features wasm-executor
cargo test -p fuel-core-chain-config
cargo test -p fuel-core-tests --test integration_tests local_node
```

If dependencies, `fuel-vm`, or STF changed, also run:

```bash
./version-compatibility/build-historical-node.sh
cargo check --manifest-path version-compatibility/Cargo.toml --workspace --locked
cargo test --manifest-path version-compatibility/Cargo.toml --workspace --locked
```

Open the PR, wait for all CI jobs (including `publish-crates-check`, which dry-runs `FuelLabs/publish-crates@v1`, and the KMS/S3/Redis integration tests) to pass, get required reviews, and merge.

---

## 3. Cutting and Publishing the GitHub Release

Publishing is triggered by **publishing a GitHub Release** (`on: release: types: [published]`) in both [`ci.yml`](../../.github/workflows/ci.yml) and [`docker-images.yml`](../../.github/workflows/docker-images.yml). Pushing a bare git tag does **not** run crate, binary, or release Docker publishing.

1. Confirm the post-merge `CI` run on `master` (or the `release/vX.Y.Z` branch) is healthy before publishing, so you do not have to move a tag after a CI failure.
2. Create and publish the GitHub Release (via GitHub UI or `gh release create`):
   - **Tag**: `vX.Y.Z` (must match `workspace.package.version` in `Cargo.toml`; validated by [`.github/workflows/scripts/verify_tag.sh`](../../.github/workflows/scripts/verify_tag.sh)).
   - **Target**: The merged commit on `master` (or the head of `release/vX.Y.Z`).
   - **Notes**: Copy the `CHANGELOG.md` entry for `X.Y.Z` and/or append GitHub's generated release notes.

---

## 4. Post-Publish Verification and Downstream Effects

Once the GitHub Release is published, two workflows run automatically:

### 1. `CI` workflow (`release: published`)
- **`verify-tag-version`** and **`verifications-complete`** must pass before any publishing starts.
- **`publish-crates`**: Runs `FuelLabs/publish-crates@v1` (`publish-delay: 60000` — 60s between crates) using `CARGO_REGISTRY_TOKEN`. Expect ~30–60 minutes for all publishable workspace crates to land on crates.io.
- **`publish-fuel-core-binary`**: Cross-compiles and strips `fuel-core`, `fuel-core-keygen`, and `fuel-core-wasm-executor.wasm`, then uploads `fuel-core-<X.Y.Z>-<target>.tar.gz` assets to the GitHub Release for all four targets:
  - `x86_64-unknown-linux-gnu`
  - `aarch64-unknown-linux-gnu`
  - `x86_64-apple-darwin`
  - `aarch64-apple-darwin`

> **Critical check:** `publish-fuel-core-binary` is configured with `continue-on-error: true` in `.github/workflows/ci.yml`. A green workflow run does **not** guarantee binaries were uploaded. Always inspect the GitHub Release page (or `gh release view vX.Y.Z`) to confirm all 4 `.tar.gz` assets are present, and verify `publish-crates` succeeded in the workflow run.

### 2. `Docker Images` workflow (`release: published`)
Builds and pushes multi-arch (`linux/amd64`, `linux/arm64`) and auxiliary images tagged with `X.Y.Z` / `vX.Y.Z` to GHCR (`ghcr.io/fuellabs/*`) and Amazon ECR Public (`fuellabs/*`):
- `fuel-core`
- `fuel-core-debug` (with `DEBUG_SYMBOLS=true`)
- `fuel-core-e2e-client`

### 3. Automated Follow-ups
- **Downstream notification:** [`releasy-dependency-commits.yml`](../../.github/workflows/releasy-dependency-commits.yml) notifies `FuelLabs/fuels-rs` (via [`repo-plan.toml`](../../.github/workflows/repo-plan.toml)) on pushes to `master`.
- **README network versions:** [`update_readme_versions.yml`](../../.github/workflows/update_readme_versions.yml) polls `mainnet`, `testnet`, and `devnet` `/v1/graphql` (`nodeInfo.nodeVersion`) hourly and opens a PR updating the version table in [`README.md`](../../README.md) once networks deploy the new release.
