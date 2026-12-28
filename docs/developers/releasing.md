# Releasing Fuel Core

This document describes the end-to-end process for cutting and publishing a new version of `fuel-core`, derived from the repository's CI workflows, executor version checks, and release history.

---

## 1. Release Types and Branching

Before starting, determine two axes for the release:

1. **Branching cadence**
   - **Standard release (from `master`)**: Used for regular minor and patch releases (e.g., `v0.48.0`–`v0.48.5`). Cut a release PR branch from `master` (e.g., `release/vX.Y.Z`) targeting `master`.
   - **Backport / hotfix patch release (from the prior release ref)**: Used when `master` has moved on to a newer minor version and a patch is needed on an older series (e.g., `v0.47.1`–`v0.47.4`, `v0.41.7`–`v0.41.10`). Create a new `release/vX.Y.Z` branch from the prior release ref, cherry-pick the fixes onto it, and tag its head. The release branch is never merged anywhere. See [Backport flow](#backport-flow).

2. **Protocol scope**
   - **Off-chain-only release** (e.g., `v0.48.2`–`v0.48.4`): No changes to the state transition function (STF), `fuel-vm`, or on-chain consensus rules. Reuses the existing `LATEST_STATE_TRANSITION_VERSION`.
   - **STF / On-chain / FuelVM upgrade release** (e.g., `v0.48.0`; `v0.48.1`, STF 33 → 34 with FuelVM `0.66.4`; `v0.48.5`, STF 34 → 35 with FuelVM `0.66.5`): Changes block execution semantics, `fuel-vm`, or WASM executor behavior. Increments `LATEST_STATE_TRANSITION_VERSION` by `1` and updates the bundled local-testnet chainspec and snapshot.
     > **Note:** Shipping a release with a bumped STF version only distributes the new native/WASM executor. Activating that STF version on live networks is a separate on-chain network upgrade.

---

## 2. Preparing the Release PR

Below, `PREV` is the prior release tag in the same series (e.g., `v0.48.4` for `v0.48.5`, `v0.47.3` for `v0.47.4`).

### Standard flow

Create a branch from `master`. The release PR targets `master` and is merged after review:

```bash
git checkout master && git pull
git checkout -b release/vX.Y.Z
```

### Backport flow

Example: `v0.47.4`, cut from `release/v0.47.3` after `master` moved to `0.48.x`.

| Role | Ref | `v0.47.4` example |
|------|-----|-------------------|
| Prior release ref (base) | `release/vA.B.C` (or tag `vA.B.C`) | `release/v0.47.3` |
| New release branch | `release/vX.Y.Z` | `release/v0.47.4` |
| Cherry-pick PRs | head `cherrypick/...`, base `release/vX.Y.Z` | [#3273](https://github.com/FuelLabs/fuel-core/pull/3273) |
| Comparison PR (review + CI only, **never merged**) | head `release/vX.Y.Z`, base `release/vA.B.C` | [#3267](https://github.com/FuelLabs/fuel-core/pull/3267) `[DO NOT MERGE] Release v0.47.4` |
| Tag commit | head of `release/vX.Y.Z` | `6241f5c3b9` (`(cherrypick) Improve redis publish performance (#3272) (#3273)`) |

```bash
git fetch origin --tags
git checkout -b release/vX.Y.Z origin/release/vA.B.C   # or "$PREV" if no release branch exists
git push -u origin release/vX.Y.Z
```

1. Land each fix on `release/vX.Y.Z` via a cherry-pick PR (`git cherry-pick -x <sha>`) based on `release/vX.Y.Z`.
2. Commit the version bump (steps 2.1–2.4) directly on `release/vX.Y.Z`.
3. Open the comparison PR (`release/vX.Y.Z` → `release/vA.B.C`) for review and CI.
4. After the release is published from the head of `release/vX.Y.Z`, close the comparison PR without merging.

### Step 2.0: Audit Scope Against the Prior Release

Compare the release candidate against `PREV`, including dependency changes made in the release PR itself. `git diff "$PREV"` compares against the working tree, so run this before opening the PR and again after steps 2.1–2.3:

```bash
# Executor / on-chain code paths
git diff --stat "$PREV" -- crates/services/executor crates/services/upgradable-executor/wasm-executor
# FuelVM manifest pin (FuelVM is imported as `fuel-vm-private` in Cargo.toml)
git diff "$PREV" -- Cargo.toml | grep -E '^[-+].*fuel-(vm-private|tx|asm|types|crypto|merkle|storage)\b'
# Resolved FuelVM-family versions in the lockfile
R='^name = "fuel-(vm|tx|asm|types|crypto|merkle|storage)"$'
diff <(git show "$PREV":Cargo.lock | grep -A1 -E "$R") <(grep -A1 -E "$R" Cargo.lock)
```

A FuelVM change can appear only in `Cargo.toml`/`Cargo.lock` without touching executor source. For example, the `v0.48.5` release PR bumped FuelVM `0.66.4` → `0.66.5`. If any of these show changes, treat the release as an STF upgrade release unless a maintainer confirms otherwise.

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

Open the PR, wait for all CI jobs (including `publish-crates-check`, which dry-runs `FuelLabs/publish-crates@v1`, and the KMS/S3/Redis integration tests) to pass, and get required reviews. Merge it for a standard release. For a backport, do **not** merge the comparison PR.

---

## 3. Cutting and Publishing the GitHub Release

Publishing is triggered by **publishing a GitHub Release** (`on: release: types: [published]`) in both [`ci.yml`](../../.github/workflows/ci.yml) and [`docker-images.yml`](../../.github/workflows/docker-images.yml). Pushing a bare git tag does **not** run crate, binary, or release Docker publishing.

1. Identify the **tag commit**:
   - Standard: the release PR's merge commit on `master`.
   - Backport: the head of `release/vX.Y.Z` (`git rev-parse origin/release/vX.Y.Z`).
2. Require a successful `CI` run for that **exact SHA** before publishing, so you do not have to move a tag after a CI failure (`gh run list --workflow ci.yml --commit <sha>`):
   - Standard: the post-merge `push` run on `master`.
   - Backport: `ci.yml` only runs `push` CI on `master`, so no push run will appear for `release/v*`. Use the comparison PR's CI run if its head SHA equals the tag commit (e.g., [`v0.47.4` PR CI](https://github.com/FuelLabs/fuel-core/actions/runs/24589470018)), or dispatch one: `gh workflow run ci.yml --ref release/vX.Y.Z`.
3. Create and publish the GitHub Release (via GitHub UI or `gh release create vX.Y.Z --target <sha>`):
   - **Tag**: `vX.Y.Z` (must match `workspace.package.version` in `Cargo.toml`; validated by [`.github/workflows/scripts/verify_tag.sh`](../../.github/workflows/scripts/verify_tag.sh)).
   - **Target**: The tag commit from step 1.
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

#### Recovering from a partial crate publish

`publish-crates` can fail after some crates are already on crates.io. For `v0.48.5` it failed three times after the release was public and succeeded on [attempt 4](https://github.com/FuelLabs/fuel-core/actions/runs/48134874720/attempts/4).

1. **Keep tag `vX.Y.Z` on the same commit.** Do not delete, move, or re-create the tag or the GitHub Release.
2. **Diagnose** from the failed job logs. For recoverable failures (rate limits, registry or network errors, timeouts), re-run the failed jobs on the same run: `gh run rerun <run-id> --failed`.
3. **If the fix needs source changes** after any crate has published, cut a new patch version (`vX.Y.Z+1`). Published crate versions cannot be overwritten.
4. **Check the entire expected crate set** before calling the release done (34 publishable crates for `v0.48.5`):

   ```bash
   cargo metadata --no-deps --format-version 1 \
     | jq -r '.packages[] | select(.publish != []) | .name' \
     | while read c; do
         curl -sf -A fuel-core-release-check "https://crates.io/api/v1/crates/$c/X.Y.Z" >/dev/null \
           && echo "ok      $c" || echo "MISSING $c"
       done
   ```

### 2. `Docker Images` workflow (`release: published`)
Builds and pushes images tagged with `X.Y.Z` / `vX.Y.Z` to GHCR (`ghcr.io/fuellabs/*`) and Amazon ECR Public (`fuellabs/*`):
- `fuel-core`: multi-arch (`linux/amd64`, `linux/arm64`), built natively per arch, pushed to GHCR, then mirrored to ECR Public.
- `fuel-core-debug` (with `DEBUG_SYMBOLS=true`): single-arch (runner arch, `linux/amd64`).
- `fuel-core-e2e-client`: single-arch (runner arch, `linux/amd64`).

### 3. Automated Follow-ups
- **Downstream notification:** [`releasy-dependency-commits.yml`](../../.github/workflows/releasy-dependency-commits.yml) notifies `FuelLabs/fuels-rs` (via [`repo-plan.toml`](../../.github/workflows/repo-plan.toml)) on pushes to `master`.
- **README network versions:** [`update_readme_versions.yml`](../../.github/workflows/update_readme_versions.yml) polls `mainnet`, `testnet`, and `devnet` `/v1/graphql` (`nodeInfo.nodeVersion`) hourly and opens a PR updating the version table in [`README.md`](../../README.md) once networks deploy the new release.
