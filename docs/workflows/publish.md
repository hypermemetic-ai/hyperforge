# Publish

## A chain of crates and Cabal packages

From the workspace, by package name:

```bash
hf build package_diff --name hypermemetic --include menger                 # what is unpublished
hf build publish --name hypermemetic --include menger                      # dry run of everything menger needs
hf build publish --name hypermemetic --include menger --execute true       # for real
```

It takes what the included packages need first (`--closure false`: only them), skips versions the registry holds, and groups the rest in dependency order. It dry-runs every group first, each against the others' checkouts, and publishes nothing unless all pass. With `--execute true` it publishes group by group, stops at the first failure naming what is and is not published, and tags each `<package>-v<version>` locally. Push the tags yourself. A glob like `plexus-*` catches crates and Cabal packages: read the plan.

Logs: `~/.local/state/hyperforge/publish/<time>/`.

### Order a Cargo release and keep local paths

Select a final consumer. Hyperforge finds the prerequisites in the named
workspace and visits each one before its consumers. For example, if
`dashboard` uses `widgets` and `widgets` uses `runtime`, the order is
`runtime`, `widgets`, `dashboard`. There is no list of steps to maintain.

With Axon, preview the order and edits offline, then rehearse against the
registry. Keep `--execute` off until you have reviewed the report. Both
clients use the same dependency and version checks.

```bash
axon -j -P 44104 hyperforge build publish_plan --name studio --include dashboard
axon -j -P 44104 hyperforge build publish --name studio --include dashboard --sync-patches true
```

| Command | Effect |
| --- | --- |
| `hf build publish_plan --name studio` | Inventory every Cargo package offline. Show positions, private packages, local blockers and conditional version edits. |
| `hf build publish_plan --name studio --include dashboard` | Limit the inventory to the consumer and its dependencies. |
| `hf build publish --name studio --include dashboard --sync-patches true` | Check the index, skip versions it holds and rehearse every remaining upload. Restore the rehearsed manifests and lockfiles. |
| `hf build publish --name studio --include dashboard --sync-patches true --execute true` | Rehearse first, then publish, confirm and update local references one package at a time. |

The offline plan reads local manifests. A `candidate` can still need a
version, a license, credentials or a registry check. A `private` entry stays
out of publication. A `blocked` entry includes the local reason. An offline
edit is conditional on the target being released. Use `--exclude` to omit
packages or `--closure false` to select only the named packages. A required
path-only dependency needs a publishable target in the release.

For example, once crates.io confirms `runtime` at `1.2.3`, a consumer can
still work against its checkout.

```toml
[dependencies]
rt = { package = "runtime", path = "../runtime", version = "=1.2.3" }
```

Hyperforge follows renamed, build, development and target-specific
dependencies, and updates inherited versions in `[workspace.dependencies]`.
Selected local development dependencies also count when computing the
order. A cycle stops the release. The package and checkout must both match.
The same rule covers workspace `[patch.crates-io]` entries and configurations
created by `build link`. When multiple registry versions share a package name,
only requirements compatible with the patched version move. Other registries,
Git dependencies and hand-written Cargo configuration files stay unchanged.

Synchronization is opt-in for crates.io workspaces. It uses the versions in
the source manifests. It does not bump packages or change publication settings.
Native uploads explicitly target crates.io and refuse an overridden index.
Custom steps must honor `HF_PUBLISH_CRATES` for one package at a time, including
workspace peers, and publish to the registry being checked.

The rehearsal temporarily supplies proposed versions so Cargo can package
path-only dependencies. Execution keeps a change only after the index shows
the exact version as available and not yanked. Hyperforge commits just the
changed manifests required by pending uploads, leaves other consumer edits
local, and creates local release tags. It never pushes these changes.
Unrelated staged files stay staged. Resolve uncommitted edits in affected
manifests before execution.

If an upload fails or its version stays unconfirmed, later packages stop.
The summary separates `unconfirmed` uploads from `not_published` packages.
An unconfirmed upload may still become visible. Check the index before
retrying the same command. Confirmed versions are skipped on retry and can
repair missing local pins without uploading again. Each `requirement_bumped`
event identifies the manifest and old and new requirements. Only events
with `dry_run = false` report a persistent edit.

### Wait for crates.io and check a running release

For a native Cargo workspace release with `--sync-patches true --execute true`,
Hyperforge waits automatically when crates.io explicitly rejects an upload
with HTTP 429 and gives a retry time. Cargo uploads a source archive. Skipping
its local verification would leave the registry's upload limit in effect.
One workspace can have one active release or rehearsal at a time.

```sh
axon -j -P 44104 hyperforge build publish --name studio --include dashboard --sync-patches true --execute true
axon -j -P 44104 hyperforge build publish_status --name studio
axon -j -P 44104 hyperforge build publish_stop --name studio --run "$run"
```

Use the `run` value from the status response for a stop request. Closing
the client leaves the worker running. A `publish_progress` event in the
`waiting` state gives the current package, next attempt, UTC `retry_at`
and confirmed packages. A stop interrupts a wait or takes effect between
steps. An upload in progress finishes confirmation and local pin updates.
After a daemon restart an unfinished run shows as `interrupted`. Check
the registry and repeat the publish command to continue.

Each rejection keeps its own log. The worker retries only that package,
up to three times, after checking the registry, Git revision, shipped
files and manifests again. It spaces subsequent uploads using the
[crates.io limits](https://crates.io/docs/rate-limits) for the exhausted
category. New names and updates have separate allowances. Pass
`--wait-for-rate-limit false` to return on the first rejection. Unknown
errors, uncertain uploads, changed sources, a new owner of a previously
unused name and invalid deadlines stop the release. Custom steps, dry
runs and other registries never retry automatically.

### Independent Cargo roots in one checkout

By default the chain reads the root package and its Cargo workspace members.
To add independent packages or workspaces, put their directories in the
checkout's `.hyperforge/chain.toml`. The checkout can have no root manifest.

```toml
cargo_roots = ["wire", "wire/endpoint"]
```

Use literal paths inside the checkout. List each root once and leave its
members to Cargo workspace discovery. Each workspace keeps its own dependency
order, exclusions and publish settings. The checkout still owns all tags.
Run the workspace form of `build publish` with explicit package names.
Hyperforge checks for repeated or missing names, ambiguous packages and
undiscovered local build or runtime dependencies before querying registries.
Packages marked `publish = false` or `publish = []` stay out of the plan.

### Custom publish steps

A repo with its own publish step declares it in `.hyperforge/config.toml`:

```toml
[publish]
crates = ["menger-tickets-api", "menger"]
dry_run = "scripts/publish.sh dry-run"
execute = "scripts/publish.sh publish"
```

## One repo, any channel

```bash
hf build publish --org hypermemetic-ai --name plexus-protocol --channel hackage              # dry run
hf build publish --org hypermemetic-ai --name plexus-protocol --channel hackage --execute true
```

Channels: `crates.io`, `hackage`, `npm`, `pypi`. Without `--execute true` it only runs the channel's dry run.

## Tokens

`secrets://cargo/token`, `secrets://hackage/token`, `secrets://npm/token`, `secrets://pypi/token` (see [secrets](secrets.md)). A token reaches the tool through its environment or a 0600 file removed afterwards, never a command line. For crates.io, cargo's own credential provider (e.g. `pass`) wins when configured.

## Push the tags it made

A published crate's revision is tagged `<crate>-v<version>` in its checkout. The tag is pushed by name:

```
hf repos push_tags --path ~/dev/.../plexus-login --tags plexus-login-v0.5.0                  # plan
hf repos push_tags --path ~/dev/.../plexus-login --tags plexus-login-v0.5.0 --execute true   # push
```

It pushes each named tag as `refs/tags/<tag>` and no other ref, to `origin` unless `--remote` names another. A name that is no tag in the checkout refuses the whole call. A tag the remote holds at the same commit is `up_to_date`; at another commit it is `rejected` and left where it is: a tag is never forced.
