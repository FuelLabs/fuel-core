---
name: fuel-core-release
description: Release fuel-core (prepare release PR, cut off-chain or STF upgrade version, backport patch release, or publish and verify a GitHub release). Use whenever asked to cut, prepare, bump, or publish a fuel-core release.
---

Interactive runbook for preparing and publishing a `fuel-core` release. For background context and workflow rationale, read [docs/developers/releasing.md](../../../docs/developers/releasing.md).

## Step 1: Intake — classify the release

Before modifying any files, inspect current repository state:
- Current `workspace.package.version` in `Cargo.toml`
- Current `LATEST_STATE_TRANSITION_VERSION` in `crates/types/src/blockchain/header.rs` and tail of `Executor::CRATE_VERSIONS` in `crates/services/upgradable-executor/src/executor.rs`
- Recent tags (`git tag -l --sort=-v:refname | head -n 10`) and pending entries under `.changes/`

Then use `ask_question` (or ask directly if a question needs freeform input like the version string) to confirm all five release parameters with the user:

1. **Branching model**:
   - Standard release from `master` (Recommended for current minor/patch series)
   - Backport / hotfix patch release from an existing `release/vX.Y.Z` branch
2. **Target version (`X.Y.Z`)**: Suggest the next patch and next minor based on `Cargo.toml`.
3. **Protocol scope**:
   - Off-chain-only release (reuses `LATEST_STATE_TRANSITION_VERSION`)
   - STF / FuelVM / on-chain upgrade release (bumps `LATEST_STATE_TRANSITION_VERSION` + local-testnet chainspec and snapshot)
4. **Changelog mode**:
   - Manual fold into `CHANGELOG.md` + delete `.changes/*/*.md` in the PR, labeled `no changelog` (Recommended — matches `v0.48.3`–`v0.48.5`)
   - Automated via `.github/workflows/create_version.yml` (`pr release` + `no changelog` labels with `## Version X.Y.Z` PR body)
5. **Execution scope**:
   - Prepare release PR only (stop once PR CI passes or is ready for review)
   - End-to-end through GitHub Release publication and artifact verification

**Done when:** All five parameters are explicitly confirmed by the user.

## Step 2: Prepare branch and audit scope

1. Confirm working tree is clean. Check out and pull the confirmed base (`master` or target `release/vX.Y.Z`), then create `release/vX.Y.Z`.
2. Inspect `.changes/{breaking,added,changed,fixed,removed}/*.md` and `git log <last-tag>..HEAD --oneline`.
3. Cross-check scope: if the user picked **off-chain-only**, verify commits since `<last-tag>` did not modify `fuel-vm*`, `crates/services/executor`, `crates/services/upgradable-executor/wasm-executor`, or on-chain consensus types. If they did, pause and re-confirm scope with the user.

**Done when:** Clean release branch is checked out and release scope matches commits since the prior tag.

## Step 3: Update versions, executor mapping, lockfiles, and changelog

1. **Root `Cargo.toml`**:
   - Set `[workspace.package]` `version = "X.Y.Z"`.
   - Set `version = "X.Y.Z"` on every workspace member entry under `[workspace.dependencies]` (`fuel-core`, `fuel-core-bin`, `fuel-core-*`, `fuel-gas-price-algorithm`).
2. **`crates/services/upgradable-executor/src/executor.rs` (`CRATE_VERSIONS`)** and STF files:
   - *Off-chain-only*: Leave `LATEST_STATE_TRANSITION_VERSION` unchanged. Replace the previous off-chain entry's crate key in `CRATE_VERSIONS` with `"X-Y-Z"` mapped to `LATEST_STATE_TRANSITION_VERSION` (hyphens, no dots; no duplicate integers or gaps).
   - *STF / on-chain upgrade*:
     - Increment `LATEST_STATE_TRANSITION_VERSION` by `1` in `crates/types/src/blockchain/header.rs`.
     - Pin the previous release in `CRATE_VERSIONS` to its explicit integer and append `("X-Y-Z", LATEST_STATE_TRANSITION_VERSION)`.
     - Update `bin/fuel-core/chainspec/local-testnet/chain_config.json` (`OVERRIDE_CHAIN_CONFIGS=true cargo test -p fuel-core-tests --test integration_tests local_node`) and update its insta snapshot `crates/chain-config/src/config/snapshots/fuel_core_chain_config__config__chain__tests__snapshot_local_testnet_config.snap`.
3. **Lockfiles**:
   - Run `cargo check --workspace` so `Cargo.lock` updates workspace crate versions to `X.Y.Z`.
   - Only if dependencies, `fuel-vm`, or the compatibility baseline changed, refresh `version-compatibility/Cargo.lock` without dropping unrelated pins (see `version-compatibility/forkless-upgrade/README.md`).
4. **Changelog**:
   - *Manual mode*: Insert `## [Version X.Y.Z]` directly under `## [Unreleased (see .changes folder)]` in `CHANGELOG.md` (sections in order: `Breaking`, `Added`, `Changed`, `Fixed`, `Removed`, items sorted numerically by PR number), and delete processed `.changes/*/*.md` files (keep `.gitkeep`).
   - *Automated mode*: Leave `.changes/*/*.md` and `CHANGELOG.md` untouched so `create_version.yml` generates them on `pr release`.

**Done when:** Version strings, `CRATE_VERSIONS`, lockfiles, STF/chainspec (if STF release), and changelog state match the confirmed parameters.

## Step 4: Verify locally

Run the CI-matching format check (`RUST_VERSION_FMT` from `.github/workflows/ci.yml`, per `AGENTS.md`):

```bash
cargo +nightly-2025-09-28 fmt --all
cargo +nightly-2025-09-28 fmt --all -- --check
```

Run release-critical checks:

```bash
cargo sort -w --check
./.github/workflows/scripts/verify_openssl.sh
cargo test -p fuel-core-upgradable-executor version_check
cargo test -p fuel-core-upgradable-executor --features wasm-executor
FUEL_ALWAYS_USE_WASM=true cargo test -p fuel-core --lib executor --features wasm-executor
cargo test -p fuel-core-chain-config
cargo test -p fuel-core-tests --test integration_tests local_node
cargo clippy -p fuel-core-upgradable-executor -p fuel-core-types -p fuel-core-chain-config -- -D warnings
```

If dependencies, `fuel-vm`, or STF changed, also run:

```bash
./version-compatibility/build-historical-node.sh
cargo check --manifest-path version-compatibility/Cargo.toml --workspace --locked
cargo test --manifest-path version-compatibility/Cargo.toml --workspace --locked
```

**Done when:** Formatting, sorting, OpenSSL check, `version_check`, executor/WASM tests, chain-config/local-node tests, clippy, and applicable compatibility tests pass.

## Step 5: Open release PR and shepherd CI

1. Ask user confirmation before committing, pushing `release/vX.Y.Z`, and opening the PR.
2. Open the PR targeting the base branch:
   - Always attach label `no changelog`.
   - For automated changelog mode, use `.github/PULL_REQUEST_TEMPLATE/bump_version.md` (`## Version X.Y.Z` in body), attach `pr release`, and pull the bot commit once `create_version.yml` pushes `Generate changelog for v.X.Y.Z`.
3. Monitor PR CI until `check-changelog`, `rustfmt`, `lint-toml-files`, `prevent-openssl`, `cargo-verifications`, `publish-crates-check`, and integration suites pass.
4. Wait for maintainer review/merge. Stop here if the user selected **Prepare release PR only**.

**Done when:** Release PR is merged and the post-merge push `CI` run on the target commit is green.

## Step 6: Publish GitHub Release and verify artifacts

1. Ask user confirmation before publishing the GitHub Release (`on: release: types: [published]` immediately publishes crates to crates.io, uploads release binaries, and pushes Docker images).
2. Create and publish GitHub Release `vX.Y.Z` targeting the merged commit (tag `vX.Y.Z` must match `Cargo.toml` `workspace.package.version` per `.github/workflows/scripts/verify_tag.sh`).
3. Monitor the `release`-triggered `CI` and `Docker Images` workflow runs and verify every artifact:
   - `verify-tag-version` and `verifications-complete` passed.
   - `publish-crates` succeeded (typically 30–60 minutes due to `publish-delay: 60000`).
   - All four binary archives exist on `gh release view vX.Y.Z`:
     - `fuel-core-X.Y.Z-x86_64-unknown-linux-gnu.tar.gz`
     - `fuel-core-X.Y.Z-aarch64-unknown-linux-gnu.tar.gz`
     - `fuel-core-X.Y.Z-x86_64-apple-darwin.tar.gz`
     - `fuel-core-X.Y.Z-aarch64-apple-darwin.tar.gz`
     (`publish-fuel-core-binary` uses `continue-on-error: true`, so never rely solely on a green workflow badge.)
   - `Docker Images` succeeded for `fuel-core`, `fuel-core-debug`, and `fuel-core-e2e-client`.
4. If STF was bumped, remind the user that activating the new `StateTransitionBytecodeVersion` on live networks is a separate upgrade step.

**Done when:** GitHub Release `vX.Y.Z` is published and crates.io, all 4 binary tarballs, and Docker images are verified.
