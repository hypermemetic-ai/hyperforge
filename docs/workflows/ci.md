# CI

A repo declares pipelines in `.hyperforge/pipelines.toml`; register the repo once and each pipeline appears under `ci`:

```toml
[[pipeline]]
name = "menger-app"

[[pipeline.stage]]
name = "build"
run = "deploy/pipeline image"      # sh -c, in the repo
trigger = "auto"                   # runs when a run starts; "manual" is the default
outputs = ["image"]                # key=value lines written to $HF_OUTPUTS

[[pipeline.stage]]
name = "deploy-local"
needs = ["build"]                  # its outputs arrive as $IMAGE
run = "deploy/pipeline local --image \"$IMAGE\""
```

```bash
hf ci add --path ~/dev/.../menger
hf ci pipelines
hf ci 'pipeline[name=menger-app]' start                             # a run; auto stages start
hf ci 'pipeline[name=menger-app]' trigger --run 7 --stage deploy-local
hf ci 'pipeline[name=menger-app]' watch --run 7 --follow true
hf ci 'pipeline[name=menger-app]' log --run 7 --stage build
hf ci 'pipeline[name=menger-app]' cancel --run 7 --stage deploy-local
```

Axon selects the same registered pipeline by name. Quote the brackets so
the shell passes the address unchanged.

```bash
axon -P 44104 hyperforge ci pipelines
axon -P 44104 hyperforge ci 'pipeline[name=menger-app]' describe
axon -P 44104 hyperforge ci 'pipeline[name=menger-app]' runs --limit 5
```

After `start` or `trigger` acknowledges a run, disconnecting ends the
subscription. Use `cancel` to stop the stage. If a stage fails, Axon prints
the run events and returns a failing exit status for `start` or `trigger`.
Reading the run with `get` or `watch` still succeeds.

A non-zero exit, a missing output or a timeout fails the stage. Runs and logs live in `~/.local/state/hyperforge/ci/`; a stage running when hyperforge restarts is marked failed.

A shell command in every member, outside any pipeline: `hf build foreach --name hypermemetic --cmd 'cargo check'`.

## Does it build and pass: `[ci]` runners

A repo's `.hyperforge/config.toml` lists runners under `[ci]`, quickest first. By convention 0 is a quick check, 1 a full build, 2 the same in a container, and higher levels are custom gates (PERF-6 at 3 in plexus-core, plexus-macros and plexus-transport). Nothing to register: `ci run` reads them where they are.

```toml
[[ci.runners]]
type = "local"                     # or "docker": the repo is mounted at /workspace in `image`
build = ["cargo", "check"]         # joined with spaces, sh -c, in the repo
test = ["cargo", "test", "--lib"]
timeout_secs = 300                 # default 300; the step's process group is killed past it
```

```bash
hf ci run --path ~/dev/.../plexus-core                 # every local runner, build then test
hf ci run --path ~/dev/.../plexus-core --level 3       # one runner: the PERF-6 gate
hf ci run --name hypermemetic --level 0                # every member with [ci], a result table at the end
hf ci run --name hypermemetic --include 'plexus-*' --test false
hf ci run --name hypermemetic --level 2 --dry-run true # the steps, not run
```

A failed step stops that repo's later steps; the other repos still run. The run ends with `runner_summary` (its `table` has a row per repo: passed, failed with the step and exit, or skipped with why: no `[ci]`, `skip_validate`, no such level, no checkout) and with an error when anything failed, so a script sees a non-zero exit.

## Which Rust repositories build for browser WebAssembly?

Register this checkout once on a trusted Hyperforge runner. The inventory runs
on demand. Change `HF_WASM_WORKSPACES` in `.hyperforge/pipelines.toml` to
the space-separated names of local Hyperforge workspaces on that runner.
Each name selects a YAML file from `$HF_CONFIG/workspaces` (by default
`~/.config/hyperforge/workspaces`). Only select trusted checkouts. Cargo
executes their build scripts and procedural macros as the runner user.

Install Python 3.9+ with PyYAML, Rust and Cargo. For C dependencies, make
Clang with WebAssembly support and llvm-ar available on PATH or set
`CC_wasm32_unknown_unknown` and `AR_wasm32_unknown_unknown`. The runner
also recognizes these tools in `~/.local/opt/wasm-llvm/bin`.

```bash
rustup target add wasm32-unknown-unknown
axon -P 44104 hyperforge ci add --path "$(pwd -P)"
axon -P 44104 hyperforge ci 'pipeline[name=wasm-compat]' start

# Replace 2 with the run number returned by start
axon -j -P 44104 hyperforge ci 'pipeline[name=wasm-compat]' get --run 2
axon -P 44104 hyperforge ci 'pipeline[name=wasm-compat]' log --run 2 --stage inventory

# To check one workspace outside CI
python3 scripts/wasm_compat.py hypermemetic --timeout 300
```

The stage first tests the scanner on disposable Git repositories. Then it
discovers tracked Cargo manifests, expands workspace members once and builds
each default-feature library and binary separately. It uses the current working
tree, local Cargo cache and existing lockfiles with `--offline --locked`.
Populate dependencies and resolve stale lockfiles in the owning project before
retrying. Each product has a five-minute timeout by default.

| Checkout result | How to read it |
| --- | --- |
| pass | All tested products built. |
| partial | At least one built and another failed or lacks evidence. |
| failed | All tested products returned build errors. |
| unknown | No success and at least one inconclusive result such as a missing dependency. |
| skipped | No eligible products. Examples include host-only proc macros and binaries behind explicit feature flags. |

The CI stage succeeds when it obtains at least one conclusive checkout result.
Read its counts and log to find failures. The `report` output points to a
run-specific JSON file under `target/wasm-compat/` on the runner. It includes
workspace, checkout, revision, dirty flag, Cargo commands and paths to failure
logs. A checkout in two workspaces counts twice. Treat raw logs as local data.

A product marked `wasm` emitted a module with the WebAssembly magic bytes.
A `library` built for the target and may need a consuming application to link
it. A build error can also affect native builds. This inventory neither runs
browser code nor tests WASI or optional feature combinations.
