# Forking into another organization

To rework repositories away from where they are released, fork them into an organization of their own:

```bash
hf repos fork --org hypermemetic-ai --to hyperforks --names plexus-core,plexus-macros     # what would be done
hf repos fork --org hypermemetic-ai --to hyperforks --include 'plexus-*' --execute true   # do it
```

`--names` is a comma-separated list; `--include` is a glob over the repos registered under `--org`; both may be given. Without `--execute true` it only reads: each repository is reported `planned`, `exists` or `failed`.

Each repository is handled on its own:

- one the destination already holds as a fork of the same source is left as it is (`exists`);
- a name the destination holds for something else is refused;
- one that is forked, or was already, is added to the destination's repos here, so every other command works on it.

It runs on GitHub, with the destination's token or `github/_default`. A private repository is forked only when its organization allows forking private repositories.
