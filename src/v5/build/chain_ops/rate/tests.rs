use super::*;
use crate::v5::build::chain_ops::{git, progress, PublishArgs};
use std::fs;
use std::path::Path;

const REJECTION: &str = "    Uploading hf71 v0.1.0
error: failed to publish hf71 v0.1.0 to registry at https://crates.io

Caused by:
  the remote server responded with an error (status 429 Too Many Requests): You have published too many new crates in a short period of time. Please try again after Thu, 17 Dec 2026 06:39:09 GMT and see https://crates.io/docs/rate-limits for more details.";

#[test]
fn follow_only_a_known_rejection_for_this_crate() {
    let due: DateTime<Utc> = "2026-12-17T06:39:09Z".parse().unwrap();
    let now = due - TimeDelta::minutes(8);
    let retry = Some(due + TimeDelta::seconds(3));
    let parse = |s: &str, bucket: Bucket| bucket.rejection(s, "hf71", "0.1.0", now);
    assert_eq!(parse(REJECTION, Bucket::NewName), retry);
    assert_eq!(parse(REJECTION, Bucket::Update), None);
    let update = REJECTION.replace("new crates", "updates to existing crates");
    assert_eq!(parse(&update, Bucket::Update), retry);
    for bad in [
        REJECTION.replace("429", "403"),
        REJECTION.replace("06:39:09", "soon"),
        REJECTION.replace("06:39:09", "08:39:09"),
        REJECTION.replace("06:39:09", "06:10:00"),
        REJECTION.replace("v0.1.0", "v0.1.1"),
        REJECTION.replace("hf71", "unrelated"),
        REJECTION.replace("https://crates.io", "https://example.test"),
        format!("    Uploaded hf71 v0.1.0\n{REJECTION}"),
        format!("{REJECTION}\nerror: connection lost"),
    ] {
        assert_eq!(parse(&bad, Bucket::NewName), None, "{bad}");
    }
}

#[test]
fn pace_only_the_exhausted_allowance() {
    let mut pace = Pace::default();
    let now = Utc::now();
    pace.uploaded(Bucket::NewName, now);
    assert!(pace.new_name.is_none());
    *pace.slot(Bucket::NewName) = Some(now);
    pace.uploaded(Bucket::NewName, now + TimeDelta::seconds(19));
    pace.uploaded(Bucket::Update, now);
    assert!(pace.update.is_none());
    *pace.slot(Bucket::Update) = Some(now);
    pace.uploaded(Bucket::Update, now);
    assert_eq!(pace.update, Some(now + TimeDelta::minutes(1)));
    assert_eq!(pace.new_name, Some(now + TimeDelta::minutes(10)));
}

fn fixture(dir: &Path) -> PublishArgs {
    let repo = dir.join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/lib.rs"), "").unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname='hf71'\nversion='0.1.0'\n",
    )
    .unwrap();
    git(&repo, &["init", "-q", "-b", "main"]).unwrap();
    git(&repo, &["config", "user.name", "fixture"]).unwrap();
    git(&repo, &["config", "user.email", "fixture@example.test"]).unwrap();
    git(&repo, &["config", "commit.gpgSign", "false"]).unwrap();
    git(&repo, &["add", "."]).unwrap();
    git(&repo, &["commit", "-qm", "fixture"]).unwrap();
    PublishArgs {
        repos: vec![("org/repo".into(), repo)],
        include: vec!["hf71".into()],
        exclude: vec![],
        closure: true,
        execute: true,
        sync_patches: true,
        wait_for_rate_limit: true,
        token: None,
        hackage_secret: None,
        log_dir: dir.join("publish/run1"),
        context: vec![],
        workspace: Some("sample".into()),
    }
}

#[derive(Debug, Clone, Copy)]
enum DuringWait {
    Disconnect,
    Stop,
    Commit,
    Dirty,
    Taken,
    Malformed,
}

async fn exercise(change: DuringWait) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let args = fixture(root);
    let repo = &args.repos[0].1;
    let state = &root.join("publish");
    let index = root.join("index");
    let registry = Registry {
        index: format!("file://{}", index.display()),
        dl: String::new(),
    };
    fs::create_dir_all(index.join("hf/71")).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (chain, crates, plan) =
        sync::select(&tx, &args.repos, &args.include, &[], true, false).unwrap();
    let g = Group {
        n: 1,
        kind: chain.crates[0].kind,
        repo: args.repos[0].0.clone(),
        repo_dir: repo.clone(),
        ws_root: repo.clone(),
        crates,
        custom: None,
        crates_io: true,
        bucket: Some(Bucket::NewName),
    };
    let mut sources = sync::Sources::default();
    sources.capture(std::slice::from_ref(&g)).unwrap();
    let mut pace = Pace::default();
    let mut run = Run::start(&args).unwrap();
    let mut attempts = vec![];
    let worker = upload(
        &tx,
        &mut run,
        &mut pace,
        &chain,
        &g,
        &sources,
        &plan,
        &registry,
        |attempt| {
            attempts.push(attempt);
            std::future::ready(if attempt == 1 {
                Outcome::Rejected(Utc::now() + TimeDelta::milliseconds(100))
            } else {
                Outcome::Ok
            })
        },
    );
    let operator = async move {
        let Some(BuildEvent::PublishProgress { progress: waiting }) = rx.recv().await else {
            panic!("missing retry deadline");
        };
        drop(rx);
        assert_eq!(waiting.state, Stage::Waiting);
        assert_eq!(waiting.attempt, 2);
        assert_eq!(waiting.current, ["hf71"]);
        assert!(waiting.retry_at.is_some());
        let BuildEvent::PublishProgress { progress: seen } =
            progress::inspect(state, "sample", None).unwrap()
        else {
            panic!("no live worker")
        };
        assert_eq!(seen.run, waiting.run);
        assert_eq!(seen.retry_at, waiting.retry_at);
        assert!(progress::inspect(state, "sample", Some("earlier")).is_err());
        match change {
            DuringWait::Disconnect => {}
            DuringWait::Stop => {
                progress::inspect(state, "sample", Some(&seen.run)).unwrap();
            }
            DuringWait::Commit => {
                git(repo, &["commit", "--allow-empty", "-qm", "changed"]).unwrap();
            }
            DuringWait::Dirty => fs::write(repo.join("src/lib.rs"), "// changed").unwrap(),
            DuringWait::Taken => fs::write(
                index.join("hf/71/hf71"),
                r#"{"name":"hf71","vers":"0.1.0","yanked":false}"#,
            )
            .unwrap(),
            DuringWait::Malformed => fs::write(index.join("hf/71/hf71"), "denied").unwrap(),
        }
    };
    let (result, ()) = tokio::join!(worker, operator);
    if matches!(change, DuringWait::Disconnect) {
        result.unwrap();
        assert_eq!(attempts, [1, 2]);
        return;
    }
    assert_eq!(attempts, [1]);
    assert!(
        matches!(
            (change, &result),
            (DuringWait::Stop, Err(Failure::Stopped))
                | (
                    DuringWait::Commit,
                    Err(Failure::Blocked("source_changed", _))
                )
                | (DuringWait::Dirty, Err(Failure::Blocked("dirty", _)))
                | (
                    DuringWait::Taken,
                    Err(Failure::Blocked("registry_changed", _))
                )
                | (DuringWait::Malformed, Err(Failure::Blocked("registry", _)))
        ),
        "{change:?}: {result:?}"
    );
}

#[tokio::test]
async fn resume_after_disconnect_and_recheck_every_attempt() {
    for change in [
        DuringWait::Disconnect,
        DuringWait::Stop,
        DuringWait::Commit,
        DuringWait::Dirty,
        DuringWait::Taken,
        DuringWait::Malformed,
    ] {
        tokio::time::timeout(Duration::from_secs(10), exercise(change))
            .await
            .unwrap();
    }
}

#[test]
fn one_worker_per_workspace_and_interrupted_receipts_never_restart() {
    let temp = tempfile::tempdir().unwrap();
    let mut args = fixture(temp.path());
    let root = args.log_dir.parent().unwrap().to_owned();
    let run = Run::start(&args).unwrap();
    let active = run.status.clone();
    args.log_dir = root.join("run2");
    assert!(matches!(Run::start(&args), Err(("publish_busy", _))));
    drop(run);
    let inspect = || {
        let BuildEvent::PublishProgress { progress } =
            progress::inspect(&root, "sample", None).unwrap()
        else {
            unreachable!()
        };
        progress
    };
    assert_eq!(inspect().state, Stage::Failed);
    let receipt = fs::read_dir(&root)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "json"))
        .unwrap();
    fs::write(receipt, serde_json::to_vec(&active).unwrap()).unwrap();
    assert_eq!(inspect().state, Stage::Interrupted);
    assert!(progress::inspect(&root, "sample", Some(&active.run)).is_err());
    let next = Run::start(&args).unwrap();
    assert_eq!(inspect().run, "run2");
    assert!(progress::inspect(&root, "sample", Some(&active.run)).is_err());
    assert!(!next.stopping().unwrap());
}
