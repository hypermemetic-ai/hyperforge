//! The crates.io-specific checks for version synchronization. Keep selection,
//! grouping, rehearsal and upload in the existing chain publisher.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::rate::Bucket;
use super::{chain, err, git, note, rel, send, BuildEvent, Chain, CrateNode, Group, Registry, Tx};
use crate::v5::build::patches::{Edit, File, Plan};

pub(super) fn select(
    tx: &Tx,
    repos: &[(String, PathBuf)],
    include: &[String],
    exclude: &[String],
    closure: bool,
    inventory: bool,
) -> Result<(Chain, Vec<usize>, Plan), String> {
    let mut chain = chain::discover_cargo(repos);
    for w in &chain.warnings {
        note(tx, w);
    }
    let all: Vec<_> = (0..chain.crates.len()).collect();
    let mut plan = Plan::new(&chain, &all)?;
    plan.local_edges(&mut chain);
    let (selected, notes) = chain::select_inner(&chain, include, exclude, closure, inventory)?;
    plan.restrict(&chain, &selected);
    for n in notes {
        note(tx, n);
    }
    let mut named = BTreeSet::new();
    for name in include.iter().filter(|name| !name.contains(['*', '?'])) {
        if !named.insert(name) {
            return Err(format!("duplicate include {name}"));
        }
        if chain.index_of(name).is_none() {
            return Err(format!("no Cargo package found for {name}"));
        }
    }
    if !inventory {
        chain::validate_release(&chain, include, &selected)?;
    }
    for &i in &selected {
        let c = &chain.crates[i];
        semver::Version::parse(&c.version).map_err(|e| format!("{}: {e}", c.name))?;
        if c.name.is_empty()
            || !c
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(format!("invalid crates.io name {:?}", c.name));
        }
        for d in &c.deps {
            let Some(path) = &d.path else { continue };
            if !inventory && d.kind != chain::DepKind::Dev && !path.join("Cargo.toml").is_file() {
                return Err(format!(
                    "{} needs {} at {}",
                    c.name,
                    d.package,
                    path.display()
                ));
            }
            if let Some(j) = chain.index_of(&d.package).filter(|j| selected.contains(j)) {
                if !path
                    .canonicalize()
                    .is_ok_and(|p| chain.crates[j].dir.canonicalize().is_ok_and(|q| p == q))
                {
                    return Err(format!(
                        "{} needs {} from a different checkout at {}",
                        c.name,
                        d.package,
                        path.display()
                    ));
                }
            } else if !inventory && d.kind != chain::DepKind::Dev && d.req.is_none() {
                return Err(format!("{} needs {} by path with no version; include a publishable dependency or give it a registry version", c.name, d.package));
            }
        }
    }
    Ok((chain, selected, plan))
}

pub(super) fn events(tx: &Tx, plan: &Plan, edits: &[Edit], dry_run: bool) {
    for edit in edits {
        let f = &plan.files[edit.index];
        for ch in &edit.changes {
            send(
                tx,
                BuildEvent::RequirementBumped {
                    manifest: f.path.display().to_string(),
                    repo: f.repo.clone(),
                    key: ch.key.clone(),
                    package: ch.package.clone(),
                    table: ch.table.clone(),
                    old: ch.old.clone(),
                    new: ch.new.clone(),
                    dry_run,
                },
            );
        }
    }
}

pub(super) fn preview(
    tx: &Tx,
    chain: &Chain,
    sel: &[usize],
    plan: &Plan,
) -> Result<Vec<Edit>, String> {
    let edits = plan.edits(sel.iter().map(|&i| &chain.crates[i]))?;
    events(tx, plan, &edits, true);
    Ok(edits)
}

pub(super) fn inventory(tx: &Tx, chain: &Chain, sel: &[usize], plan: &Plan) {
    let order = match chain::patch_order(chain, sel) {
        Ok(o) => o,
        Err(e) => return err(tx, "cycle", e),
    };
    note(tx, "Offline order. Edits are conditional on each target becoming public and confirmed on crates.io.");
    let mut blocked = BTreeSet::new();
    for (pos, i) in order.into_iter().flatten().enumerate() {
        let c = &chain.crates[i];
        let position = u32::try_from(pos + 1).unwrap_or(u32::MAX);
        // Keep the rest of the inventory visible even when another checkout
        // is absent. Executable plans still fail before any registry call.
        let reason = if c.publish {
            chain::validate_release(chain, &[], &[i]).err().or_else(|| {
                c.deps
                    .iter()
                    .filter(|d| d.kind != chain::DepKind::Dev)
                    .find_map(|d| {
                        let path = d.path.as_ref()?;
                        if !path.join("Cargo.toml").is_file() {
                            return Some(format!(
                                "Missing local dependency {} at {}",
                                d.package,
                                path.display()
                            ));
                        }
                        let ready = chain
                            .index_of(&d.package)
                            .is_some_and(|j| sel.contains(&j) && !blocked.contains(&j));
                        (d.req.is_none() && !ready)
                            .then(|| format!("{} needs a release or a registry version", d.package))
                    })
            })
        } else {
            Some("Cargo publication to crates.io is disabled".into())
        };
        if reason.is_some() {
            blocked.insert(i);
        }
        let action = if !c.publish {
            "private"
        } else if reason.is_some() {
            "blocked"
        } else {
            "candidate"
        };
        send(
            tx,
            BuildEvent::PublishPlanned {
                position,
                group: position,
                name: c.name.clone(),
                version: c.version.clone(),
                repo: c.repo.clone(),
                action: action.into(),
                reason,
            },
        );
    }
    if let Err(e) = preview(tx, chain, sel, plan) {
        err(tx, "validation", e);
    }
}

/// Rehearse against other pending crates, including peers of this package.
/// Cargo keeps their path dependencies, but strips paths from the package
/// being verified. Give both routes a single source of types. A confirmed
/// path dependency can be in a separate workspace and have paths of its own.
pub(super) fn rehearsal_patches(
    chain: &Chain,
    groups: &[Group],
    current: &Group,
    held: &[usize],
) -> Vec<(String, PathBuf)> {
    let mut patch: Vec<_> = groups
        .iter()
        .filter(|g| g.kind == chain::PackageKind::Cargo && g.n != current.n)
        .flat_map(|g| g.crates.iter().copied())
        .collect();
    let mut seen: BTreeSet<_> = patch.iter().copied().collect();
    let workspaces: BTreeSet<_> = patch.iter().map(|&i| &chain.crates[i].ws_root).collect();
    for &i in held {
        let c = &chain.crates[i];
        if c.kind == chain::PackageKind::Cargo && workspaces.contains(&c.ws_root) && seen.insert(i)
        {
            patch.push(i);
        }
    }
    if current.crates_io {
        // select() checked each path against the selected checkout. Limit
        // this walk to the exact versions the registry already confirmed.
        let available: BTreeMap<_, _> = held
            .iter()
            .map(|&i| (chain.crates[i].name.as_str(), i))
            .collect();
        let mut next = 0;
        while next < patch.len() {
            for dep in &chain.crates[patch[next]].deps {
                if dep.path.is_some() {
                    if let Some(&i) = available.get(dep.package.as_str()) {
                        if seen.insert(i) {
                            patch.push(i);
                        }
                    }
                }
            }
            next += 1;
        }
    }
    patch
        .into_iter()
        .map(|i| {
            let c = &chain.crates[i];
            (c.name.clone(), c.dir.clone())
        })
        .collect()
}

/// Only an exact, non-yanked row is evidence of deployment. An existing
/// yanked release cannot be overwritten by another upload of that version.
pub(super) async fn pending(registry: &Registry, c: &CrateNode) -> Result<Option<Bucket>, String> {
    let rows = tokio::time::timeout(Duration::from_secs(10), registry.checked_versions(&c.name))
        .await
        .map_err(|_| format!("{}: registry timed out", c.name))??;
    match rows.iter().find(|p| p.version == c.version) {
        Some(p) if p.yanked => Err(format!("{} {} is yanked", c.name, c.version)),
        Some(_) => Ok(None),
        None if rows.is_empty() => Ok(Some(Bucket::NewName)),
        None => Ok(Some(Bucket::Update)),
    }
}

pub(super) async fn confirm(registry: &Registry, c: &CrateNode) -> Result<(), String> {
    let interval = if registry.index.starts_with("file://") {
        Duration::from_millis(30)
    } else {
        Duration::from_secs(2)
    };
    for attempt in 0..6 {
        if attempt != 0 {
            tokio::time::sleep(interval).await;
        }
        if pending(registry, c).await?.is_none() {
            return Ok(());
        }
    }
    Err(format!(
        "{} {} is not visible on the registry yet",
        c.name, c.version
    ))
}

/// The manifests and managed configuration used by pending uploads.
pub(super) fn needed(chain: &Chain, file: &File, pending: &[Group]) -> bool {
    pending.iter().any(|g| {
        file.repo_dir == g.repo_dir
            && (file.config
                || file.path == g.ws_root.join("Cargo.toml")
                || g.crates
                    .iter()
                    .any(|&i| file.path == chain.crates[i].manifest))
    })
}

/// The execute phase may outlive the person who started it. Remember what
/// we rehearsed, advancing only across our own path-limited pin commits.
#[derive(Default)]
pub(super) struct Sources(BTreeMap<PathBuf, String>);

impl Sources {
    pub(super) fn capture(&mut self, groups: &[Group]) -> Result<(), String> {
        for g in groups.iter().filter(|g| g.bucket.is_some()) {
            if !self.0.contains_key(&g.repo_dir) {
                self.0.insert(
                    g.repo_dir.clone(),
                    git(&g.repo_dir, &["rev-parse", "HEAD"])?,
                );
            }
        }
        Ok(())
    }

    pub(super) fn check(&self, dir: &Path) -> Result<(), String> {
        if let Some(expected) = self.0.get(dir) {
            if &git(dir, &["rev-parse", "HEAD"])? != expected {
                return Err(format!("{}: HEAD changed since rehearsal", dir.display()));
            }
        }
        Ok(())
    }

    fn committed(&mut self, dir: &Path) -> Result<(), String> {
        if let Some(expected) = self.0.get_mut(dir) {
            let head = git(dir, &["rev-parse", "HEAD"])?;
            if git(dir, &["rev-parse", &format!("{}^", head.trim())])? != *expected {
                return Err(format!("{}: HEAD changed during pin commit", dir.display()));
            }
            *expected = head;
        }
        Ok(())
    }
}

/// Apply exactly the versions just confirmed. Keep a pending upload's repo
/// clean with a path-limited commit. Other consumers stay as local edits.
pub(super) fn apply(
    tx: &Tx,
    chain: &Chain,
    plan: &mut Plan,
    confirmed: &[usize],
    pending: &[Group],
    sources: &mut Sources,
) -> Result<(), String> {
    let edits = plan.edits(confirmed.iter().map(|&i| &chain.crates[i]))?;
    if !edits.is_empty() {
        plan.apply(&edits)?;
        events(tx, plan, &edits, false);
    }
    let mut repos: BTreeMap<_, Vec<String>> = BTreeMap::new();
    for f in &mut plan.files {
        if f.pending && !f.config && needed(chain, f, pending) {
            f.pending = false;
            repos
                .entry((f.repo.clone(), f.repo_dir.clone()))
                .or_default()
                .push(rel(&f.repo_dir, &f.path));
        }
    }
    for ((repo, dir), files) in repos {
        plan.check()?;
        sources.check(&dir)?;
        let mut args = vec![
            "commit",
            "-q",
            "--only",
            "-m",
            "chore(deps): pin confirmed Cargo releases (hyperforge build publish)",
            "--",
        ];
        args.extend(files.iter().map(String::as_str));
        git(&dir, &args)
            .map_err(|e| format!("{repo}: confirmed versions written, commit failed: {e}"))?;
        sources.committed(&dir)?;
        let hash = git(&dir, &["rev-parse", "--short", "HEAD"])?;
        send(
            tx,
            BuildEvent::BumpCommitted {
                repo,
                path: dir.display().to_string(),
                commit: Some(hash.trim().to_owned()),
                files,
            },
        );
    }
    Ok(())
}
