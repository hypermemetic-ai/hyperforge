# Hyperforge

Hyperforge runs the workspace's repos as one: status across every checkout,
ticket worktrees, local cross-repo development, version bumps, releases,
publishing to crates.io, Hackage and npm, release assets, pull requests and
pipelines. The daemon serves native Plexus Layers over a loopback WebSocket.
The [compatibility bridge](compat/) is a separate crate for older services.
Update callers to Axon before replacing a daemon that accepts Synapse.

Use the Axon build from the Layers release kit to discover the service.

```bash
axon -P 44104 hyperforge
axon -P 44104 hyperforge status
axon -P 44104 hyperforge build publish --help
axon -j -P 44104 hyperforge build publish_plan --name studio
```

Replace `studio` with a registered workspace. With `-j`, each event goes
to standard output on its own line. A failed call can still return a final
report. Check the exit status and read the error from standard error.

Axon shows the supported flags in `--help`. Three flags use longer names
to keep generated TypeScript clients valid. Use `--import-repos` with
`orgs bootstrap`, `--is-private` with `repos migrate`, and `--is-protected`
with `repos protect`.

The workflow examples use this Axon alias.

```bash
alias hf='axon -P 44104 hyperforge'
hf                       # namespaces and root methods
hf build                 # a namespace's methods
hf build bump --help     # one method's parameters
```

Nothing that writes runs without asking for it: methods that change a remote,
a registry or many repos plan by default and act with `--execute true`, or
take `--dry-run true`. Read the plan first.

## Workflows

| I want to | Read |
|---|---|
| set up a new machine or org | [onboarding](docs/workflows/onboarding.md) |
| see where every repo stands | [orient](docs/workflows/orient.md) |
| start work on a ticket | [start a ticket](docs/workflows/ticket.md) |
| change crates in several repos at once | [cross-repo development](docs/workflows/cross-repo.md) |
| move versions | [bump](docs/workflows/bump.md) |
| cut a release of one repo, with files attached | [release](docs/workflows/release.md) |
| publish crates, Cabal packages or npm packages | [publish](docs/workflows/publish.md) |
| open a pull request | [pull requests](docs/workflows/pr.md) |
| fork repositories into another organization | [forking](docs/workflows/fork.md) |
| push to every forge a repo lives on | [mirroring](docs/workflows/mirroring.md) |
| find and fix repos that moved on the forge | [doctor](docs/workflows/doctor.md) |
| run pipelines | [CI](docs/workflows/ci.md) |
| list, push or delete container images | [images](docs/workflows/images.md) |
| store a token | [secrets](docs/workflows/secrets.md) |

## Install and run

Cargo downloads the five Layers release candidates from crates.io and checks
their hashes against `Cargo.lock`. The end-to-end check needs Python 3.11 or later, Git
and Axon. It starts a separate daemon with temporary state.

```bash
cargo build --locked --release --bin hyperforge
# Optional end-to-end check with Axon and disposable repos
HF_BIN="${CARGO_TARGET_DIR:-target}/release/hyperforge" python3 scripts/layers_axon.py
```

Install the tested binary and start the user service.

```bash
install -m755 "${CARGO_TARGET_DIR:-target}/release/hyperforge" ~/.local/bin/hyperforge
ln -sf hyperforge ~/.local/bin/hyperforge-v5          # the name the service unit runs
install -Dm644 deploy/systemd/hyperforge.service ~/.config/systemd/user/hyperforge.service
systemctl --user daemon-reload && systemctl --user enable --now hyperforge
hf status                                             # answers on 44104
journalctl --user -u hyperforge -f                    # its log
```

After replacing a running binary, run `systemctl --user restart hyperforge`.

Each connection receives the Layers greeting immediately. The old
`--layers-only` flag remains accepted for existing launchers.

## Service implementation

`hyperforge-methods` binds each marked Rust method directly to a Layers
stream. The public input fields come from the same signature that decodes
arguments. Each namespace declares a typed event record and a discriminator
enum derived from the Rust events. Fields shared by different variants may
be optional or JSON when their types conflict. The existing flat event
format is preserved. `schema` returns the native interface description.

```sh
axon -j -P 44104 hyperforge build schema --method publish
axon -j -P 44104 hyperforge ci 'pipeline[name=wasm-compat]' runs --limit 2
cargo tree -p hyperforge -e normal
cargo test --locked -p hyperforge
cargo test --locked -p plexus-legacy-layers
```

## Where things live

```
~/.config/hyperforge/
├── config.yaml              provider_map, default_workspace
├── secrets.yaml             secrets://… (0600)
├── orgs/<org>.yaml          an org: forge, credentials, repos
├── workspaces/<name>.yaml   a workspace: its path and members
└── ci.yaml                  repos whose pipelines are registered
~/.local/state/hyperforge/   publish logs, CI runs
<repo>/.hyperforge/config.toml     a repo's org and forges (name defaults to its directory)
<repo>/.hyperforge/pipelines.toml  its pipelines
```

## Also in this repo

- `driver/`: `hyperforge-driver`, the deploy-driver contract (`cargo doc -p hyperforge-driver`).
- `vault/`: the secrets vault (`vault/README.md`).
- `scripts/auth-walk.py`: walks every token hyperforge still needs; `scripts/bootstrap.sh`: zero to cloned on a new machine.

## License

See `Cargo.toml`.
