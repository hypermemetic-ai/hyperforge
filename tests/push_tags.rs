//! HYPERFORGE-67: `repos push_tags` pushes named tags of a checkout to its
//! remote and nothing else, plans until told to execute, and never moves a
//! tag the remote holds.

use std::path::{Path, PathBuf};
use std::process::Command;

use hyperforge::v5::ops::git::{push_tags, TagState};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// What `remote` holds under refs/tags, sorted.
fn remote_tags(remote: &Path) -> Vec<String> {
    let mut t: Vec<String> = git(remote, &["tag", "--list"]).lines().map(str::to_string).collect();
    t.sort();
    t
}

/// A bare remote and a clone of it with one commit on `main`, pushed, and
/// two tags the remote does not have: `v1` (lightweight) and `v2` (annotated).
fn rig(tmp: &Path) -> (PathBuf, PathBuf) {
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
    git(&work, &["tag", "v1"]);
    git(&work, &["tag", "-a", "v2", "-m", "two"]);
    (remote, work)
}

fn names(tags: &[&str]) -> Vec<String> {
    tags.iter().map(|t| (*t).to_string()).collect()
}

#[test]
fn a_named_tag_is_pushed_and_only_that_one() {
    let tmp = tempfile::tempdir().unwrap();
    let (remote, work) = rig(tmp.path());
    git(&work, &["switch", "-c", "side"]);
    git(&work, &["commit", "--allow-empty", "-m", "unpushed"]);

    let done = push_tags(&work, "origin", &names(&["v1"]), true).unwrap();

    assert_eq!(done.len(), 1);
    assert_eq!(done[0].state, TagState::Pushed);
    assert_eq!(done[0].commit, git(&work, &["rev-parse", "v1^{commit}"]));
    assert_eq!(remote_tags(&remote), vec!["v1"], "v2 stays in the checkout");
    assert_eq!(git(&remote, &["rev-parse", "v1"]), done[0].commit);
    assert_eq!(git(&remote, &["branch", "--list"]).lines().count(), 1, "no branch went with it");
}

#[test]
fn it_plans_until_told_to_execute() {
    let tmp = tempfile::tempdir().unwrap();
    let (remote, work) = rig(tmp.path());

    let done = push_tags(&work, "origin", &names(&["v1", "v2"]), false).unwrap();

    assert!(done.iter().all(|t| t.state == TagState::Planned), "{done:?}");
    assert!(remote_tags(&remote).is_empty(), "a plan pushes nothing");
}

#[test]
fn an_annotated_tag_is_pushed_and_then_up_to_date() {
    let tmp = tempfile::tempdir().unwrap();
    let (remote, work) = rig(tmp.path());

    assert_eq!(push_tags(&work, "origin", &names(&["v2"]), true).unwrap()[0].state, TagState::Pushed);
    assert_eq!(git(&remote, &["rev-parse", "v2^{commit}"]), git(&work, &["rev-parse", "v2^{commit}"]));

    let again = push_tags(&work, "origin", &names(&["v2"]), true).unwrap();
    assert_eq!(again[0].state, TagState::UpToDate);
}

#[test]
fn a_name_that_is_no_tag_refuses_the_whole_call() {
    let tmp = tempfile::tempdir().unwrap();
    let (remote, work) = rig(tmp.path());

    let err = push_tags(&work, "origin", &names(&["v1", "v9"]), true).unwrap_err();

    assert_eq!(err.code(), "unknown_tag");
    assert!(err.to_string().contains("v9"), "{err}");
    assert!(remote_tags(&remote).is_empty(), "v1 was not pushed either");
    // A branch name, a refspec and an option are no tags.
    for bad in ["main", "v1:refs/heads/main", "--force", "refs/tags/*"] {
        assert_eq!(push_tags(&work, "origin", &names(&[bad]), true).unwrap_err().code(), "unknown_tag", "{bad}");
    }
    assert!(remote_tags(&remote).is_empty());
}

#[test]
fn a_tag_the_remote_holds_elsewhere_is_never_moved() {
    let tmp = tempfile::tempdir().unwrap();
    let (remote, work) = rig(tmp.path());
    push_tags(&work, "origin", &names(&["v1"]), true).unwrap();
    let theirs = git(&remote, &["rev-parse", "v1"]);
    git(&work, &["commit", "--allow-empty", "-m", "two"]);
    git(&work, &["tag", "-f", "v1"]);

    for execute in [false, true] {
        let done = push_tags(&work, "origin", &names(&["v1", "v2"]), execute).unwrap();
        assert!(matches!(&done[0].state, TagState::Rejected(why) if why.contains(&theirs)), "{done:?}");
        assert_eq!(git(&remote, &["rev-parse", "v1"]), theirs, "the remote's v1 is where it was");
        // The other tag of the same call still goes.
        assert_eq!(done[1].state, if execute { TagState::Pushed } else { TagState::Planned });
    }
}
