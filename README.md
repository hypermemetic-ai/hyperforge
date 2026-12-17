# Hyperforge

Hyperforge runs the workspace's repos as one: status across every checkout,
ticket worktrees, local cross-repo development, version bumps, releases,
publishing to crates.io, Hackage and npm, release assets, pull requests and
pipelines. The daemon serves Axon over Plexus Layers and Synapse over
JSON-RPC on the same loopback port. Both clients use the same configuration,
secrets and pipeline runs.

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
with `repos protect`. Synapse keeps `--import`, `--private`, and `--protected`.

The workflow examples use this Synapse alias.

```bash
alias hf='synapse -P 44104 lforge-v5 hyperforge'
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

This branch uses the five private Layers packages from the LSHIP-9 offline
kit. Before the first Cargo command, use Python 3.12+ to verify their pinned
checksums and prepare the local sources. The script also accepts
`HYPERFORGE_LAYERS_REGISTRY` or looks for a sibling
`LSHIP-9-review/offline/registry`. Repeating it checks the installed files.
The temporary Cargo patches can be removed when the public versions ship.

```bash
python3 scripts/prepare-layers.py /path/to/LSHIP-9-review/offline/registry
cargo build --locked --release --bin hyperforge
# Optional end-to-end check with Axon, Synapse and disposable repos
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

By default, the first message on each connection selects the protocol.
For a Layers client that awaits the server hello before opening a call,
start Hyperforge with `--layers-only`. That instance sends the hello
immediately and accepts only Layers. Axon works in either mode.

`synapse` is `plexus-synapse` from Hackage. It must be on `PATH`
(`~/.local/bin` is not on a non-login ssh shell's) and wants a UTF-8 locale:
`export LANG=C.UTF-8`.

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
