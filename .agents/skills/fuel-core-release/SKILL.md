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
   - Backport / hotfix patch release from the prior release ref of an older series (e.g. `release/v0.47.3` / tag `v0.47.3` for `v0.47.4`)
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

Set `PREV` to the prior release tag in the same series (e.g. `v0.48.4` for `v0.48.5`, `v0.47.3` for `v0.47.4`).

1. Confirm working tree is clean, then create the new branch:
   - *Standard*: `git checkout master && git pull && git checkout -b release/vX.Y.Z`. The release PR targets `master`.
   - *Backport*: branch from the prior release ref, not from `master` and not from the not-yet-existing new branch:
     ```bash
     git fetch origin --tags
     git checkout -b release/vX.Y.Z origin/release/vA.B.C   # or "$PREV" if no release branch exists
     git push -u origin release/vX.Y.Z
     ```
     Land each fix on `release/vX.Y.Z` via a cherry-pick PR (`git cherry-pick -x <sha>`) whose base is `release/vX.Y.Z` (e.g. [#3273](https://github.com/FuelLabs/fuel-core/pull/3273)). Version-bump commits go directly on `release/vX.Y.Z` too.
2. Inspect `.changes/{breaking,added,changed,fixed,removed}/*.md` and `git log "$PREV"..HEAD --oneline`.
3. Run the **scope audit** below. Run it again after Step 3, because the release PR itself may bump dependencies (e.g. `v0.48.5` bumped FuelVM `0.66.4` → `0.66.5` in the release PR).

### Scope audit (release candidate vs. `$PREV`)

`git diff "$PREV"` compares against the working tree, so it includes uncommitted release-PR edits.

```bash
# Executor / on-chain code paths
git diff --stat "$PREV" -- crates/services/executor crates/services/upgradable-executor/wasm-executor
# FuelVM manifest pin (FuelVM is imported as `fuel-vm-private`)
git diff "$PREV" -- Cargo.toml | grep -E '^[-+].*fuel-(vm-private|tx|asm|types|crypto|merkle|storage)\b'
# Resolved FuelVM-family versions in the lockfile
R='^name = "fuel-(vm|tx|asm|types|crypto|merkle|storage)"$'
diff <(git show "$PREV":Cargo.lock | grep -A1 -E "$R") <(grep -A1 -E "$R" Cargo.lock)
```

If the user picked **off-chain-only** and any of these show changes (executor paths, `fuel-vm-private` version, resolved `fuel-vm`/`fuel-tx`/... versions, or on-chain consensus types), pause and re-confirm scope with the user. Treat a FuelVM version change as an STF upgrade unless a maintainer confirms otherwise (`v0.48.1`: 33 → 34; `v0.48.5`: 34 → 35).

**Done when:** Release branch exists on the correct base and the scope audit matches the confirmed protocol scope.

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

5. Re-run the Step 2 scope audit against the edited tree.

**Done when:** Version strings, `CRATE_VERSIONS`, lockfiles, STF/chainspec (if STF release), and changelog state match the confirmed parameters, and the re-run scope audit still matches the confirmed protocol scope.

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
2. Open the PR:
   - *Standard*: head `release/vX.Y.Z`, base `master`. Merged after review.
   - *Backport*: comparison PR with head `release/vX.Y.Z`, base the prior release branch (e.g. `release/v0.47.3`), titled `[DO NOT MERGE] Release vX.Y.Z` (e.g. [#3267](https://github.com/FuelLabs/fuel-core/pull/3267)). It exists only for review and PR CI. **Never merge it**; close it after the release is published.
   - Always attach label `no changelog`.
   - For automated changelog mode, use `.github/PULL_REQUEST_TEMPLATE/bump_version.md` (`## Version X.Y.Z` in body), attach `pr release`, and pull the bot commit once `create_version.yml` pushes `Generate changelog for v.X.Y.Z`.
3. Monitor PR CI until `check-changelog`, `rustfmt`, `lint-toml-files`, `prevent-openssl`, `cargo-verifications`, `publish-crates-check`, and integration suites pass.
4. Wait for maintainer review (and merge, for standard releases). Stop here if the user selected **Prepare release PR only**.
5. Identify the **tag commit** and confirm a successful `CI` run for that exact SHA:
   - *Standard*: the merge commit on `master`; the post-merge `push` `CI` run covers it.
   - *Backport*: the head of `release/vX.Y.Z` (`git rev-parse origin/release/vX.Y.Z`). `ci.yml` only runs `push` CI on `master`, so do not wait for a push run. Accept either the comparison PR's CI run, if its head SHA equals the tag commit, or a manual run: `gh workflow run ci.yml --ref release/vX.Y.Z`.
   - Check with `gh run list --workflow ci.yml --commit <sha>`.

**Done when:** Reviews are complete, the tag commit is identified, and a `CI` run for that exact SHA is green.

## Step 6: Publish GitHub Release and verify artifacts

1. Ask user confirmation before publishing the GitHub Release (`on: release: types: [published]` immediately publishes crates to crates.io, uploads release binaries, and pushes Docker images).
2. Create and publish GitHub Release `vX.Y.Z` targeting the tag commit from Step 5 (`gh release create vX.Y.Z --target <sha>`; tag `vX.Y.Z` must match `Cargo.toml` `workspace.package.version` per `.github/workflows/scripts/verify_tag.sh`). For backports, close the `[DO NOT MERGE]` comparison PR afterwards.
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
4. If `publish-crates` fails partway (some crates published, others not), recover as follows:
   - Keep tag `vX.Y.Z` on the same commit. Do not delete, move, or re-create the tag or release.
   - Read the failed job logs and diagnose. For recoverable failures (rate limits, registry or network errors, timeouts), re-run the failed job on the same run: `gh run rerun <run-id> --failed`. `v0.48.5` needed four attempts.
   - If the fix needs source changes after any crate is already on crates.io, stop and cut a new patch release (`vX.Y.Z+1`). Published crate versions cannot be overwritten.
   - Before calling it done, confirm every expected crate is published at `X.Y.Z` (34 for `v0.48.5`):
     ```bash
     cargo metadata --no-deps --format-version 1 \
       | jq -r '.packages[] | select(.publish != []) | .name' \
       | while read c; do
           curl -sf -A fuel-core-release-check "https://crates.io/api/v1/crates/$c/X.Y.Z" >/dev/null \
             && echo "ok      $c" || echo "MISSING $c"
         done
     ```
5. If STF was bumped, remind the user that activating the new `StateTransitionBytecodeVersion` on live networks is a separate upgrade step.

**Done when:** GitHub Release `vX.Y.Z` is published and every expected crate on crates.io, all 4 binary tarballs, and Docker images are verified.
