//! Local Cargo references for `build publish_plan` and `publish --sync-patches`.
//! A local reference must resolve to the selected checkout.
//! The same renderer drives the preview, rehearsal and confirmed writes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item, TableLike};

use super::chain::{self, Chain, CrateNode, ReqChange};
use super::chain_ops::{dirty, LINK_MARK};
use crate::v5::ops::git;

type Targets = BTreeMap<String, (PathBuf, String)>;

fn matches_path(base: &Path, path: &str, target: &Path) -> bool {
    base.join(path).canonicalize().is_ok_and(|p| p == target)
}

fn package<'a>(key: &'a str, item: &'a Item) -> &'a str {
    item.get("package").and_then(Item::as_str).unwrap_or(key)
}

fn accepts(req: &str, version: &str) -> bool {
    semver::VersionReq::parse(req)
        .ok()
        .zip(semver::Version::parse(version.trim_start_matches('=')).ok())
        .is_some_and(|(req, version)| req.matches(&version))
}

fn local_patches(doc: &DocumentMut, base: &Path, targets: &Targets) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if let Some(table) = doc
        .get("patch")
        .and_then(|p| p.get("crates-io"))
        .and_then(Item::as_table_like)
    {
        for (key, item) in table.iter() {
            let name = package(key, item);
            let Some((target, _)) = targets.get(name) else {
                continue;
            };
            if item
                .get("path")
                .and_then(Item::as_str)
                .is_some_and(|path| matches_path(base, path, target))
            {
                names.insert(name.to_owned());
            }
        }
    }
    names
}

fn render(file: &File, input: &str, targets: &Targets) -> Result<(String, Vec<ReqChange>), String> {
    let mut doc = parse(&file.path, input)?;
    let mut changes = Vec::new();
    let mut visit = |table: &mut dyn TableLike, label: &str| {
        for (key, item) in table.iter_mut() {
            let key = key.get();
            let name = package(key, item).to_owned();
            let Some((target, version)) = targets.get(&name) else {
                continue;
            };
            if ["workspace", "git", "registry", "registry-index"]
                .iter()
                .any(|field| item.get(*field).is_some())
            {
                continue;
            }
            let old = item
                .as_str()
                .or_else(|| item.get("version").and_then(Item::as_str))
                .unwrap_or("");
            let local = match item.get("path").and_then(Item::as_str) {
                Some(path) => matches_path(&file.base, path, target),
                None => label != "patch.crates-io" && file.uses_patch(&name, old, version),
            };
            if !local {
                continue;
            }
            if old == version {
                continue;
            }
            changes.push(ReqChange {
                key: key.to_owned(),
                package: name,
                table: label.to_owned(),
                old: old.to_owned(),
                new: version.clone(),
            });
            if item.is_str() {
                chain::set_str_keep_decor(item, version);
            } else if let Some(entry) = item.as_table_like_mut() {
                if let Some(v) = entry.get_mut("version") {
                    chain::set_str_keep_decor(v, version);
                } else {
                    entry.insert("version", toml_edit::value(version));
                }
            }
        }
    };
    if !file.config {
        chain::dependency_tables(&mut doc, &mut visit);
    }
    if file.root {
        if let Some(table) = doc
            .get_mut("patch")
            .and_then(|p| p.get_mut("crates-io"))
            .and_then(Item::as_table_like_mut)
        {
            visit(table, "patch.crates-io");
        }
    }
    let mut text = doc.to_string();
    if input.contains("\r\n") {
        text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    Ok((text, changes))
}

fn parse(path: &Path, text: &str) -> Result<DocumentMut, String> {
    text.parse().map_err(|e| format!("{}: {e}", path.display()))
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

#[derive(Debug)]
pub(super) struct File {
    pub(super) repo: String,
    pub(super) repo_dir: PathBuf,
    pub(super) path: PathBuf,
    pub(super) config: bool,
    pub(super) pending: bool,
    root: bool,
    multiple: BTreeSet<String>,
    base: PathBuf,
    expected: String,
    patched: BTreeSet<String>,
    affects: BTreeSet<String>,
}

impl File {
    // One patch can coexist with several major versions of the same
    // dependency. Keep aliases on other version lines untouched.
    fn uses_patch(&self, name: &str, req: &str, version: &str) -> bool {
        self.patched.contains(name) && (!self.multiple.contains(name) || accepts(req, version))
    }

    pub(super) fn check(&self) -> Result<(), String> {
        if read(&self.path)? != self.expected {
            return Err(format!(
                "{} changed during release, review and retry",
                self.path.display()
            ));
        }
        Ok(())
    }

    fn check_clean(&mut self, held: &Targets) -> Result<(), String> {
        self.check()?;
        let real = self.path.canonicalize().map_err(|e| e.to_string())?;
        let root = self.repo_dir.canonicalize().map_err(|e| e.to_string())?;
        if self.path.is_symlink() || !real.starts_with(root) {
            return Err(format!(
                "{} is a symlink or outside its repo",
                self.path.display()
            ));
        }
        let status = dirty(&self.repo_dir, &self.path)?;
        if status.is_empty() {
            return Ok(());
        }
        // A retry may find the local, unstaged pins left by the last attempt.
        // Accept only a byte-for-byte reconstruction from HEAD and registry
        // evidence. Never absorb a staged edit, a comment or an untracked file.
        if !held.is_empty() && status.len() == 1 && status[0].starts_with(" M ") {
            let rel = self
                .path
                .strip_prefix(&self.repo_dir)
                .map_err(|e| e.to_string())?;
            let head = git::run_in(
                &self.repo_dir,
                &["show", &format!("HEAD:{}", rel.display())],
            )?;
            let (text, changes) = render(self, &head, held)?;
            if !changes.is_empty() && text == self.expected {
                self.pending = true;
                return Ok(());
            }
        }
        Err(format!("{} has uncommitted changes", self.path.display()))
    }
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) files: Vec<File>,
    targets: Targets,
}

pub(super) struct Edit {
    pub(super) index: usize,
    pub(super) changes: Vec<ReqChange>,
    text: String,
}

impl Plan {
    pub(super) fn active(&self) -> bool {
        !self.targets.is_empty()
    }

    /// An old version here will be replaced before Cargo sees this dependency.
    pub(super) fn covers(&self, c: &CrateNode, d: &chain::DepRef) -> bool {
        self.targets.get(&d.package).is_some_and(|(_, version)| {
            d.path.is_some()
                || self.files.iter().any(|f| {
                    f.path == c.manifest
                        && f.uses_patch(&d.package, d.req.as_deref().unwrap_or(""), version)
                })
        })
    }

    pub(super) fn new(chain: &Chain, selected: &[usize]) -> Result<Self, String> {
        let mut plan = Self::default();
        for &i in selected {
            let c = &chain.crates[i];
            let dir = c
                .dir
                .canonicalize()
                .map_err(|e| format!("{}: {e}", c.name))?;
            plan.targets
                .insert(c.name.clone(), (dir, format!("={}", c.version)));
        }
        let mut roots = BTreeMap::<PathBuf, BTreeSet<String>>::new();
        let mut links = BTreeMap::<PathBuf, BTreeSet<String>>::new();
        let mut seen = BTreeSet::new();
        for (repo, dir, path) in &chain.manifests {
            // Cargo resolves config paths against the directory containing .cargo.
            let config_path = dir.join(".cargo/config.toml");
            for (path, config) in [(path, false), (&config_path, true)] {
                if !seen.insert(path.clone()) || (config && !path.is_file()) {
                    continue;
                }
                let expected = read(path)?;
                if config && !expected.starts_with(LINK_MARK) {
                    continue;
                }
                let base = if config {
                    dir
                } else {
                    path.parent().ok_or("manifest has no parent")?
                };
                let root = config
                    || !chain
                        .crates
                        .iter()
                        .any(|c| c.manifest == *path && c.ws_root != base);
                let patched = if root {
                    local_patches(&parse(path, &expected)?, base, &plan.targets)
                } else {
                    BTreeSet::new()
                };
                let scope = if config { &mut links } else { &mut roots };
                scope
                    .entry(base.to_owned())
                    .or_default()
                    .extend(patched.iter().cloned());
                plan.files.push(File {
                    repo: repo.clone(),
                    repo_dir: dir.clone(),
                    path: path.clone(),
                    config,
                    pending: false,
                    root,
                    multiple: BTreeSet::new(),
                    base: base.to_owned(),
                    expected,
                    patched,
                    affects: BTreeSet::new(),
                });
            }
        }
        // Cargo workspace members take [patch] from their workspace root.
        for file in &mut plan.files {
            let ws = chain
                .crates
                .iter()
                .find(|c| c.manifest == file.path)
                .map_or(&file.base, |c| &c.ws_root);
            if let Some(names) = roots.get(ws) {
                file.patched.extend(names.iter().cloned());
            }
            if let Some(names) = links.get(&file.repo_dir) {
                file.patched.extend(names.iter().cloned());
            }
            for name in &file.patched {
                let requirements: BTreeSet<_> = chain
                    .crates
                    .iter()
                    .filter(|c| c.ws_root == *ws)
                    .flat_map(|c| &c.deps)
                    .filter(|d| d.package == *name && d.path.is_none())
                    .filter_map(|d| d.req.as_deref())
                    .collect();
                if requirements.len() > 1 {
                    file.multiple.insert(name.clone());
                }
            }
            let (_, changes) = render(file, &file.expected, &plan.targets)?;
            file.affects
                .extend(changes.into_iter().map(|ch| ch.package));
        }
        Ok(plan)
    }

    /// A registry-only request for foo 1 does not put a local foo 2 in
    /// the release. The older line is external to this deployment graph.
    pub(super) fn local_edges(&self, chain: &mut Chain) {
        for c in &mut chain.crates {
            let file = self.files.iter().find(|f| f.path == c.manifest);
            c.deps.retain(|d| {
                let Some((_, version)) = self.targets.get(&d.package) else {
                    return true;
                };
                let Some(req) = d.req.as_deref() else {
                    return true;
                };
                d.path.is_some()
                    || accepts(req, version)
                    || file.is_some_and(|f| f.uses_patch(&d.package, req, version))
            });
        }
    }

    pub(super) fn restrict(&mut self, chain: &Chain, selected: &[usize]) {
        self.targets = self.subset(selected.iter().map(|&i| &chain.crates[i]));
        for f in &mut self.files {
            f.affects.retain(|name| self.targets.contains_key(name));
        }
    }

    pub(super) fn check(&self) -> Result<(), String> {
        self.files.iter().try_for_each(File::check)
    }

    pub(super) fn check_clean(
        &mut self,
        chain: &Chain,
        held: &[usize],
        needed: impl Fn(&File) -> bool,
    ) -> Result<(), String> {
        let held = self.subset(held.iter().map(|&i| &chain.crates[i]));
        self.files
            .iter_mut()
            .filter(|f| !f.affects.is_empty() || needed(f))
            .try_for_each(|f| f.check_clean(&held))
    }

    fn subset<'a>(&self, crates: impl IntoIterator<Item = &'a CrateNode>) -> Targets {
        let mut targets = Targets::new();
        for c in crates {
            if let Some(target) = self.targets.get(&c.name) {
                targets.insert(c.name.clone(), target.clone());
            }
        }
        targets
    }

    pub(super) fn edits<'a>(
        &self,
        crates: impl IntoIterator<Item = &'a CrateNode>,
    ) -> Result<Vec<Edit>, String> {
        let targets = self.subset(crates);
        let mut edits = Vec::new();
        for (index, file) in self.files.iter().enumerate() {
            if !file.affects.iter().any(|p| targets.contains_key(p)) {
                continue;
            }
            let (text, changes) = render(file, &file.expected, &targets)?;
            if !changes.is_empty() {
                edits.push(Edit {
                    index,
                    changes,
                    text,
                });
            }
        }
        Ok(edits)
    }

    pub(super) fn apply(&mut self, edits: &[Edit]) -> Result<(), String> {
        let mut guard = self.stage(edits)?;
        guard.backups.clear();
        for edit in edits {
            self.files[edit.index].expected.clone_from(&edit.text);
            self.files[edit.index].pending = true;
        }
        Ok(())
    }

    /// Rehearsals need a version on path-only dependencies before Cargo can
    /// package them. Restore the original bytes on every exit, including drop.
    pub(super) fn stage(&self, edits: &[Edit]) -> Result<Rehearsal, String> {
        let mut guard = Rehearsal::default();
        self.check()?;
        for edit in edits {
            let file = &self.files[edit.index];
            replace(&file.path, &file.expected, &edit.text)?;
            guard
                .backups
                .push((file.path.clone(), file.expected.clone(), edit.text.clone()));
        }
        Ok(guard)
    }
}

fn replace(path: &Path, expected: &str, new: &str) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        temp.as_file()
            .set_permissions(std::fs::metadata(path)?.permissions())?;
        temp.write_all(new.as_bytes())?;
        if std::fs::read(path)? != expected.as_bytes() {
            return Err(std::io::Error::other(
                "changed since planning, refusing to overwrite",
            ));
        }
        temp.persist(path)?;
        Ok(())
    };
    write().map_err(|e| format!("{}: {e}", path.display()))
}

#[derive(Default)]
pub(super) struct Rehearsal {
    backups: Vec<(PathBuf, String, String)>,
}

impl Rehearsal {
    pub(super) fn restore(&mut self) -> Result<(), String> {
        let mut errors = Vec::new();
        for (path, old, staged) in self.backups.drain(..).rev() {
            if let Err(e) = replace(&path, &staged, &old) {
                errors.push(e);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

impl Drop for Rehearsal {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests;
