//! HYPERFORGE-69. Exercise the release wire contract with real disposable
//! checkouts. The custom steps only copy files to a local sparse index.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use futures::StreamExt;
use hyperforge::v5::service::HyperforgeService;
use plexus_core::plexus::{Activation, PlexusStreamItem};
use serde_json::{json, Value};

async fn call(service: &HyperforgeService, method: &str, params: Value) -> Vec<Value> {
    let mut stream = service.call(method, params, None, None).await.unwrap();
    let mut result = Vec::new();
    while let Some(item) = stream.next().await {
        if let PlexusStreamItem::Data { content, .. } = item {
            result.push(content.into_value());
        }
    }
    assert!(!result.is_empty(), "{method} returned no events");
    result
}

fn events<'a>(all: &'a [Value], kind: &str) -> Vec<&'a Value> {
    all.iter().filter(|e| e["type"] == kind).collect()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

// Capture the manifest the publisher actually received. The pin must already
// be committed here, not applied to the checkout after a dependent went up.
const STEP: &str = r#"
[publish]
dry_run = 'echo "$HF_PUBLISH_CRATES" >> ../checks; echo scratch > Cargo.lock; test ! -e ../fail-dry'
execute = '''
set -eu
echo "$HF_PUBLISH_CRATES" >> ../uploads
git show HEAD:MANIFEST > "../$HF_PUBLISH_CRATES.uploaded"
cmp MANIFEST "../$HF_PUBLISH_CRATES.uploaded"
if test -e ../fail-upload; then exit 1; fi
if test -e ../lag; then echo execute > Cargo.lock; exit 0; fi
cp "../rows/$HF_PUBLISH_CRATES" "../index/hf/69/$HF_PUBLISH_CRATES"
'''
"#;

fn row(name: &str, version: &str, yanked: bool) -> String {
    format!(
        "{}\n",
        json!({"name": name, "vers": version, "yanked": yanked})
    )
}

fn manifest(dir: &str) -> &'static str {
    if dir == "ui" {
        "member/Cargo.toml"
    } else {
        "Cargo.toml"
    }
}

fn repo(ws: &Path, dir: &str, version: &str, extra: &str) {
    let name = format!("hf69-{dir}");
    let root = ws.join(dir);
    fs::create_dir_all(root.join(".hyperforge")).unwrap();
    if dir == "ui" {
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = ['member']\n",
        )
        .unwrap();
    }
    let file = root.join(manifest(dir));
    let src = file.parent().unwrap().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("lib.rs"), "").unwrap();
    fs::write(
        root.join(".hyperforge/config.toml"),
        STEP.replace("MANIFEST", manifest(dir)),
    )
    .unwrap();
    let package = format!("[package]\nname = '{name}'\nversion = '{version}'\nedition = '2021'\n");
    fs::write(file, package + extra).unwrap();
    fs::write(ws.join("rows").join(&name), row(&name, version, false)).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Fixture"]);
    git(&root, &["config", "user.email", "fixture@example.test"]);
    git(&root, &["config", "commit.gpgSign", "false"]);
    git(&root, &["config", "tag.gpgSign", "false"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "fixture"]);
}

fn assert_pin(ws: &Path, dir: &str, dependency: &str, path: &str, version: &str) {
    let manifest = fs::read_to_string(ws.join(dir).join(manifest(dir))).unwrap();
    if dir != "private" {
        assert_eq!(
            fs::read_to_string(ws.join(format!("hf69-{dir}.uploaded"))).unwrap(),
            manifest
        );
    }
    let parsed: toml::Value = toml::from_str(&manifest).unwrap();
    let dep = &parsed["dependencies"][dependency];
    assert_eq!(dep["path"].as_str(), Some(path), "{manifest}");
    assert_eq!(dep["version"].as_str(), Some(version), "{manifest}");
    if dependency == "rt" {
        assert_eq!(dep["package"].as_str(), Some("hf69-runtime"));
    }
}

// The sparse index location belongs to the process. Serialize these fixtures.
static REGISTRY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fixture(tmp: &tempfile::TempDir) -> (PathBuf, PathBuf, HyperforgeService) {
    let ws = tmp.path().join("ws");
    let config = tmp.path().join("config");
    fs::create_dir_all(config.join("workspaces")).unwrap();
    fs::create_dir_all(ws.join("rows")).unwrap();
    let workspace = format!(
        "name: chain\npath: {}\nrepos:\n- o/app\n- o/ui\n- o/runtime\n- o/private\n",
        ws.display()
    );
    fs::write(config.join("workspaces/chain.yaml"), workspace).unwrap();
    repo(&ws, "runtime", "1.2.3", "");
    repo(
        &ws,
        "ui",
        "2.1.0",
        "[dependencies]\nrt = { package = 'hf69-runtime', path = '../../runtime' }\n",
    );
    repo(
        &ws,
        "app",
        "3.0.0",
        "[dependencies]\nhf69-ui = { path = '../ui/member' }\n",
    );
    repo(
        &ws,
        "private",
        "0.1.0",
        "publish = false\n[dependencies]\nhf69-app = { path = '../app' }\n",
    );
    let index = ws.join("index");
    std::env::set_var(
        "HYPERFORGE_CRATES_INDEX",
        format!("file://{}", index.display()),
    );
    std::env::set_var(
        "HYPERFORGE_CRATES_DL",
        format!("file://{}/dl", ws.display()),
    );
    let service = HyperforgeService::with_state_dir(config, &tmp.path().join("state"));
    (ws, index, service)
}

#[tokio::test]
async fn patches_follow_confirmed_publications_and_resume_without_reuploading() {
    let _guard = REGISTRY.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (ws, index, service) = fixture(&tmp);
    // An index read would fail with NotADirectory. Planning only needs local manifests.
    fs::write(&index, "").unwrap();
    let snapshot = || {
        ["runtime", "ui", "app", "private"].map(|r| {
            let root = ws.join(r);
            (
                fs::read(root.join(manifest(r))).unwrap(),
                git(&root, &["rev-parse", "HEAD"]),
            )
        })
    };
    let initial = snapshot();
    let ev = call(
        &service,
        "build.publish_plan",
        json!({"name":"chain", "include":["hf69-*"]}),
    )
    .await;
    assert!(events(&ev, "error").is_empty(), "{ev:#?}");
    let plan = events(&ev, "publish_planned");
    let order: Vec<_> = plan.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(
        order,
        ["hf69-runtime", "hf69-ui", "hf69-app", "hf69-private"]
    );
    assert_eq!(plan[3]["action"], "private");
    assert_eq!(snapshot(), initial);
    assert!(!ws.join("checks").exists() && !ws.join("uploads").exists());

    fs::remove_file(&index).unwrap();
    fs::create_dir_all(index.join("hf/69")).unwrap();
    let mut params = json!({"name":"chain", "include":["hf69-app"], "sync_patches":true});
    let ev = call(&service, "build.publish", params.clone()).await;
    assert!(events(&ev, "error").is_empty(), "{ev:#?}");
    assert_eq!(events(&ev, "publish_summary")[0]["execute"], false);
    assert_eq!(
        fs::read_to_string(ws.join("checks")).unwrap(),
        "hf69-runtime\nhf69-ui\nhf69-app\n"
    );
    assert!(!ws.join("uploads").exists());
    assert_eq!(snapshot(), initial);
    for r in ["runtime", "ui", "app", "private"] {
        assert_eq!(git(&ws.join(r), &["status", "--porcelain"]), "");
        assert_eq!(git(&ws.join(r), &["tag", "--list"]), "");
    }

    // A pending edit outside the UI crate must not enter the release commit.
    let ui_repo = ws.join("ui");
    fs::write(ui_repo.join("unrelated"), "work in progress").unwrap();
    git(&ui_repo, &["add", "unrelated"]);

    // A successful command, an older live version and the exact version
    // yanked are insufficient. The app must remain untouched.
    params["execute"] = json!(true);
    let ui = ws.join("rows/hf69-ui");
    fs::write(
        &ui,
        row("hf69-ui", "2.0.0", false) + &row("hf69-ui", "2.1.0", true),
    )
    .unwrap();
    let ev = call(&service, "build.publish", params.clone()).await;
    assert!(!events(&ev, "error").is_empty(), "{ev:#?}");
    assert_eq!(
        events(&ev, "publish_summary")[0]["published"],
        json!(["hf69-runtime"])
    );
    let uploads = || fs::read_to_string(ws.join("uploads")).unwrap();
    assert_eq!(uploads(), "hf69-runtime\nhf69-ui\n");
    assert_eq!(snapshot()[2..], initial[2..]);
    assert_eq!(git(&ui_repo, &["tag", "--list"]), "");
    assert_pin(&ws, "ui", "rt", "../../runtime", "=1.2.3");
    assert_eq!(
        git(&ui_repo, &["diff", "--cached", "--name-only"]),
        "unrelated\n"
    );

    // Clear only the simulated bad row. The confirmed runtime is held.
    fs::remove_file(index.join("hf/69/hf69-ui")).unwrap();
    fs::write(ui, row("hf69-ui", "2.1.0", false)).unwrap();
    let ev = call(&service, "build.publish", params.clone()).await;
    assert!(events(&ev, "error").is_empty(), "{ev:#?}");
    assert_eq!(
        events(&ev, "publish_summary")[0]["published"],
        json!(["hf69-ui", "hf69-app"])
    );
    assert_pin(&ws, "app", "hf69-ui", "../ui/member", "=2.1.0");
    assert_pin(&ws, "private", "hf69-app", "../app", "=3.0.0");
    assert_eq!(uploads(), "hf69-runtime\nhf69-ui\nhf69-ui\nhf69-app\n");
    let done = snapshot();
    assert_eq!(done[3].1, initial[3].1, "a private consumer was committed");
    let ev = call(&service, "build.publish", params).await;
    assert!(events(&ev, "error").is_empty(), "{ev:#?}");
    assert_eq!(events(&ev, "publish_summary")[0]["published"], json!([]));
    assert_eq!(events(&ev, "publish_summary")[0]["skipped"], 3);
    assert_eq!(uploads(), "hf69-runtime\nhf69-ui\nhf69-ui\nhf69-app\n");
    assert_eq!(snapshot(), done);
    assert_eq!(
        git(&ui_repo, &["diff", "--cached", "--name-only"]),
        "unrelated\n"
    );
}

#[tokio::test]
async fn rehearsal_unifies_a_confirmed_path_dependency_across_workspace_roots() {
    let _guard = REGISTRY.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (ws, index, service) = fixture(&tmp);
    fs::create_dir_all(index.join("hf/69")).unwrap();
    fs::copy(
        ws.join("rows/hf69-runtime"),
        index.join("hf/69/hf69-runtime"),
    )
    .unwrap();
    // The published app sees a registry runtime. The UI being patched into
    // its rehearsal sees the same runtime by path from a separate workspace.
    let app = ws.join("app/Cargo.toml");
    let manifest = fs::read_to_string(&app).unwrap() + "hf69-runtime = '=1.2.3'\n";
    fs::write(&app, &manifest).unwrap();
    git(
        &ws.join("app"),
        &["commit", "-qam", "use the runtime directly"],
    );
    let ev = call(
        &service,
        "build.publish",
        json!({
            "name":"chain", "include":["hf69-app"], "sync_patches":true
        }),
    )
    .await;
    assert!(events(&ev, "error").is_empty(), "{ev:#?}");
    assert_eq!(events(&ev, "publish_summary")[0]["skipped"], 1);
    let steps = events(&ev, "publish_group");
    let patch = |name: &str| {
        let step = steps.iter().find(|e| e["crates"] == json!([name])).unwrap();
        let path = Path::new(step["log"].as_str().unwrap())
            .with_file_name(format!("{:02}-patch.toml", step["group"].as_u64().unwrap()));
        fs::read_to_string(path)
            .unwrap()
            .parse::<toml::Value>()
            .unwrap()
    };
    let config = patch("hf69-app");
    let paths = &config["patch"]["crates-io"];
    assert_eq!(
        paths["hf69-runtime"]["path"].as_str(),
        ws.join("runtime").to_str()
    );
    assert!(paths.get("hf69-ui").is_some() && paths.get("hf69-app").is_none());
    assert!(patch("hf69-ui")["patch"]["crates-io"]
        .get("hf69-runtime")
        .is_none());
    assert_eq!(fs::read_to_string(app).unwrap(), manifest);
    assert!(!ws.join("uploads").exists());
}

#[tokio::test]
async fn resume_a_previous_local_pin_and_never_advance_after_a_failed_step() {
    let _guard = REGISTRY.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (ws, index, service) = fixture(&tmp);
    fs::create_dir_all(index.join("hf/69")).unwrap();
    fs::copy(
        ws.join("rows/hf69-runtime"),
        index.join("hf/69/hf69-runtime"),
    )
    .unwrap();
    let ui = ws.join("ui");
    let ui_head = || git(&ui, &["rev-parse", "HEAD"]);
    let old_head = ui_head();
    let member = ui.join("member/Cargo.toml");
    let app = ws.join("app/Cargo.toml");
    let original = fs::read(&app).unwrap();
    let mut args =
        json!({"name":"chain","include":["hf69-runtime"],"sync_patches":true,"execute":true});
    let held = call(&service, "build.publish", args.clone()).await;
    assert!(events(&held, "error").is_empty(), "{held:#?}");
    assert!(events(&held, "publish_group").is_empty());
    assert!(fs::read_to_string(&member).unwrap().contains("=1.2.3"));
    assert_eq!(ui_head(), old_head);
    args["include"] = json!(["hf69-app"]);

    // A release can claim only its precise prior pins. Protect even comments.
    let pinned = fs::read_to_string(&member).unwrap();
    let extra = format!("{pinned}# my edit\n");
    fs::write(&member, &extra).unwrap();
    let dirty = call(&service, "build.publish", args.clone()).await;
    assert_eq!(events(&dirty, "error")[0]["code"], "dirty");
    assert_eq!(fs::read_to_string(&member).unwrap(), extra);
    assert!(!ws.join("checks").exists());
    fs::write(&member, &pinned).unwrap();

    fs::write(ws.join("fail-dry"), "").unwrap();
    let failed = call(&service, "build.publish", args.clone()).await;
    assert_eq!(
        events(&failed, "error")[0]["code"],
        "dry_run_failed",
        "{failed:#?}"
    );
    assert_eq!(fs::read(&app).unwrap(), original);
    assert!(!ui.join("Cargo.lock").exists() && !ws.join("uploads").exists());
    assert_eq!(ui_head(), old_head);
    fs::remove_file(ws.join("fail-dry")).unwrap();

    fs::write(ws.join("fail-upload"), "").unwrap();
    let upload = call(&service, "build.publish", args.clone()).await;
    assert_eq!(
        events(&upload, "error")[0]["code"],
        "publish_failed",
        "{upload:#?}"
    );
    assert_ne!(
        ui_head(),
        old_head,
        "the earlier local pin should be committed before upload"
    );
    assert_eq!(fs::read(&app).unwrap(), original);
    fs::remove_file(ws.join("fail-upload")).unwrap();

    fs::write(ws.join("lag"), "").unwrap();
    let lag = call(&service, "build.publish", args).await;
    let summary = events(&lag, "publish_summary")[0];
    assert_eq!(summary["unconfirmed"], json!(["hf69-ui"]));
    assert_eq!(summary["not_published"], json!(["hf69-app"]));
    assert_eq!(
        events(&lag, "error")[0]["code"],
        "registry_unconfirmed",
        "{lag:#?}"
    );
    assert_eq!(git(&ui, &["tag", "--list"]), "");
    assert_eq!(fs::read(&app).unwrap(), original);
    assert_eq!(
        fs::read_to_string(ws.join("uploads")).unwrap(),
        "hf69-ui\nhf69-ui\n"
    );
    assert_eq!(
        fs::read_to_string(ui.join("Cargo.lock")).unwrap(),
        "execute\n"
    );
}

#[tokio::test]
async fn inventory_reports_missing_paths_while_publish_stops_before_registry_access() {
    let _guard = REGISTRY.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (ws, index, service) = fixture(&tmp);
    fs::write(&index, "unreadable index").unwrap();
    fs::write(ws.join("app/Cargo.toml"),
        "[package]\nname = 'hf69-app'\nversion = '3.0.0'\n[dependencies]\nmissing = {path = '../missing'}\n").unwrap();
    let ev = call(&service, "build.publish_plan", json!({"name":"chain"})).await;
    let plan = events(&ev, "publish_planned");
    assert_eq!(plan.len(), 4, "{ev:#?}");
    let blocked = plan.iter().find(|e| e["name"] == "hf69-app").unwrap();
    assert_eq!(blocked["action"], "blocked");
    assert!(blocked["reason"].as_str().unwrap().contains("missing"));
    let ev = call(
        &service,
        "build.publish",
        json!({"name":"chain","include":["hf69-app"],"sync_patches":true,"execute":true}),
    )
    .await;
    assert_eq!(events(&ev, "error")[0]["code"], "validation", "{ev:#?}");
    assert!(!ws.join("uploads").exists() && !ws.join("checks").exists());
}

#[tokio::test]
async fn bad_index_data_cannot_authorize_an_upload_or_a_local_edit() {
    let _guard = REGISTRY.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (ws, index, service) = fixture(&tmp);
    fs::create_dir_all(index.join("hf/69")).unwrap();
    let file = ws.join("ui/member/Cargo.toml");
    let before = fs::read(&file).unwrap();
    let params =
        json!({"name":"chain","include":["hf69-runtime"],"sync_patches":true,"execute":true});
    for bad in [
        "{".into(),
        row("another-crate", "1.2.3", false),
        row("hf69-runtime", "1.2.3", true),
    ] {
        fs::write(index.join("hf/69/hf69-runtime"), bad).unwrap();
        let ev = call(&service, "build.publish", params.clone()).await;
        assert_eq!(events(&ev, "error")[0]["code"], "registry", "{ev:#?}");
        assert!(events(&ev, "publish_group").is_empty());
        assert_eq!(fs::read(&file).unwrap(), before);
    }
    // An override may drive a custom publisher, never a native crates.io upload.
    fs::remove_file(index.join("hf/69/hf69-runtime")).unwrap();
    fs::write(ws.join("runtime/.hyperforge/config.toml"), "").unwrap();
    fs::write(
        ws.join("runtime/src/lib.rs"),
        "compile_error!(\"fixture cannot publish\");",
    )
    .unwrap();
    let ev = call(&service, "build.publish", params).await;
    assert_eq!(
        events(&ev, "error")[0]["code"],
        "registry_mismatch",
        "{ev:#?}"
    );
    assert!(events(&ev, "publish_group").is_empty());
}
