//! `repos push_refs` pushes a branch by name and sets its upstream, so a
//! branch that has never been pushed goes, and a pull request can follow.

use std::path::Path;
use std::process::Command;

use hyperforge::v5::ops::git::push_refs;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A bare remote and a clone of it with one commit on `main`, pushed.
fn rig(tmp: &Path) -> std::path::PathBuf {
    let (remote, work) = (tmp.join("remote.git"), tmp.join("work"));
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main", "."]);
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-b", "main", "."]);
    git(&work, &["config", "user.email", "t@example.invalid"]);
    git(&work, &["config", "user.name", "t"]);
    git(&work, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&work, &["commit", "--allow-empty", "-m", "one"]);
    git(&work, &["push", "-u", "origin", "main"]);
    work
}

#[test]
fn a_new_branch_is_pushed_with_its_upstream() {
    let tmp = tempfile::tempdir().unwrap();
    let work = rig(tmp.path());
    git(&work, &["switch", "-c", "feature"]);
    git(&work, &["commit", "--allow-empty", "-m", "two"]);

    push_refs(&work, "origin", None).unwrap();

    assert_eq!(git(&work, &["rev-parse", "--abbrev-ref", "feature@{upstream}"]), "origin/feature");
    assert_eq!(git(&work, &["rev-parse", "origin/feature"]), git(&work, &["rev-parse", "feature"]));
}

#[test]
fn a_named_branch_is_pushed_from_another() {
    let tmp = tempfile::tempdir().unwrap();
    let work = rig(tmp.path());
    git(&work, &["branch", "side"]);

    push_refs(&work, "origin", Some("side")).unwrap();

    assert_eq!(git(&work, &["rev-parse", "--abbrev-ref", "side@{upstream}"]), "origin/side");
    assert_eq!(git(&work, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
}

#[test]
fn a_branch_already_upstream_still_pushes() {
    let tmp = tempfile::tempdir().unwrap();
    let work = rig(tmp.path());
    git(&work, &["commit", "--allow-empty", "-m", "two"]);

    push_refs(&work, "origin", None).unwrap();

    assert_eq!(git(&work, &["rev-parse", "origin/main"]), git(&work, &["rev-parse", "main"]));
}
