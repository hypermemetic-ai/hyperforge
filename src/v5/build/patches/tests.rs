use super::{chain, read, Plan, LINK_MARK};
use std::path::{Path, PathBuf};

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn package(name: &str, rest: &str) -> String {
    format!("[package]\nname = '{name}'\nversion = '1.3.0-rc.1'\n{rest}\n")
}

fn discover(root: &Path, repos: &[&str]) -> chain::Chain {
    let repos: Vec<(String, PathBuf)> = repos
        .iter()
        .map(|name| ((*name).to_owned(), root.join(name)))
        .collect();
    let graph = chain::discover_cargo(&repos);
    assert!(graph.errors.is_empty(), "{:?}", graph.errors);
    graph
}

#[test]
fn pins_the_owning_tables_and_only_the_selected_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["api", "other"] {
        write(&root.join(dir).join("Cargo.toml"), &package("api", ""));
    }
    let workspace = root.join("app/Cargo.toml");
    let member = root.join("app/member/Cargo.toml");
    let other = root.join("outside/Cargo.toml");
    let user_config = root.join("outside/.cargo/config.toml");
    write(
        &workspace,
        r"[workspace]
members = ['member']
[workspace.dependencies]
renamed = { package = 'api', path = '../api', features = ['fast'] } # retain
[patch.crates-io]
alias = { package = 'api', path = '../api', version = '0' }
[patch.other]
api = { path = '../api' }
",
    );
    write(
        &member,
        &package(
            "app",
            r"publish = false
[dependencies]
renamed.workspace = true
api = '0.3' # patched by workspace root
different = { package = 'api', path = '../../other', version = '0.5' }
remote = { package = 'api', git = 'https://example.invalid/api', version = '0.4' }
private = { package = 'api', registry = 'mirror', version = '0.4' }
[dev-dependencies.api]
path = '../../api'
[target.'cfg(unix)'.build-dependencies]
api = { path = '../../api', optional = true }
",
        ),
    );
    let original = package("outside", "[dependencies]\napi = '0.3'");
    write(&other, &original);
    let config = "[patch.crates-io]\napi = { path = '../api' }\n";
    write(&user_config, config);
    let chain = discover(root, &["app", "outside", "api"]);
    let api = chain.index_of("api").unwrap();
    let mut plan = Plan::new(&chain, &[api]).unwrap();
    let edits = plan.edits([&chain.crates[api]]).unwrap();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits.iter().map(|e| e.changes.len()).sum::<usize>(), 5);
    plan.apply(&edits).unwrap();
    let ws = read(&workspace).unwrap();
    assert!(ws.contains("features = ['fast']") && ws.contains("# retain"));
    assert_eq!(ws.matches("=1.3.0-rc.1").count(), 2);
    assert!(ws.ends_with("[patch.other]\napi = { path = '../api' }\n"));
    let text = read(&member).unwrap();
    assert_eq!(text.matches("=1.3.0-rc.1").count(), 3);
    assert!(text.contains("renamed.workspace = true"));
    assert!(text.contains("# patched by workspace root"));
    assert!(text.contains("optional = true"));
    assert!(text.contains("version = '0.5'"));
    assert_eq!(text.matches("version = '0.4'").count(), 2);
    assert_eq!(read(&other).unwrap(), original);
    assert_eq!(read(&user_config).unwrap(), config);
    assert!(plan.edits([&chain.crates[api]]).unwrap().is_empty());
}

#[test]
fn managed_link_and_manifest_restore_on_drop_and_protect_concurrent_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(&root.join("api/Cargo.toml"), &package("api", ""));
    let manifest = root.join("app/Cargo.toml");
    let original = package("app", "[dependencies]\napi = '0.3'").replace('\n', "\r\n");
    let config = root.join("app/.cargo/config.toml");
    let link = format!("{LINK_MARK}\n[patch.crates-io]\napi = {{ path = '../api' }}\n");
    write(&manifest, &original);
    write(&config, &link);
    let chain = discover(root, &["api", "app"]);
    let plan = Plan::new(&chain, &[0]).unwrap();
    let edits = plan.edits([&chain.crates[0]]).unwrap();
    assert_eq!(edits.len(), 2);
    {
        let _guard = plan.stage(&edits).unwrap();
        assert!(read(&manifest).unwrap().contains("=1.3.0-rc.1\"\r\n"));
        assert!(read(&config).unwrap().contains("=1.3.0-rc.1"));
    }
    assert_eq!(read(&manifest).unwrap(), original);
    assert_eq!(read(&config).unwrap(), link);
    let mut guard = plan.stage(&edits).unwrap();
    write(&manifest, "# a concurrent edit");
    assert!(guard.restore().is_err());
    assert_eq!(read(&manifest).unwrap(), "# a concurrent edit");
    assert_eq!(read(&config).unwrap(), link);
    assert!(plan.stage(&edits).is_err());
}

#[test]
fn selected_local_dev_edges_are_ordered_and_new_cycles_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(
        &root.join("app/Cargo.toml"),
        &package("app", "[dev-dependencies]\napi = { path = '../api' }"),
    );
    write(&root.join("api/Cargo.toml"), &package("api", ""));
    let graph = discover(root, &["app", "api"]);
    assert_eq!(
        chain::patch_order(&graph, &[0, 1]).unwrap(),
        vec![vec![1], vec![0]]
    );
    write(
        &root.join("api/Cargo.toml"),
        &package("api", "[build-dependencies]\napp = { path = '../app' }"),
    );
    let graph = discover(root, &["app", "api"]);
    assert!(chain::patch_order(&graph, &[0, 1])
        .unwrap_err()
        .contains("cycle"));
    assert!(chain::order(&graph, &[0, 1]).is_ok());
}

#[test]
fn foreign_sources_do_not_expand_the_crates_io_closure() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(
        &root.join("app/Cargo.toml"),
        &package(
            "app",
            r"[dependencies]
api = { git = 'https://example.invalid/api' }
lib = { registry = 'other', version = '1.0' }
",
        ),
    );
    write(&root.join("api/Cargo.toml"), &package("api", ""));
    write(
        &root.join("lib/Cargo.toml"),
        &package("lib", "publish = ['other']"),
    );
    let graph = discover(root, &["app", "lib", "api"]);
    assert_eq!(
        chain::select(&graph, &["app".into()], &[], true).unwrap().0,
        vec![0]
    );
    assert!(!graph.crates[1].publish);
}

#[test]
fn a_patch_does_not_collapse_parallel_versions_or_publish_an_unrelated_major() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(
        &root.join("api/Cargo.toml"),
        "[package]\nname='api'\nversion='2.3.0'\n",
    );
    write(
        &root.join("old/Cargo.toml"),
        &package("old", "[dependencies]\napi = '1'"),
    );
    let manifest = root.join("mixed/Cargo.toml");
    write(
        &manifest,
        &package(
            "mixed",
            r"[dependencies]
legacy = { package = 'api', version = '1' }
api = '2'
[patch.crates-io]
api = { path = '../api' }",
        ),
    );
    let mut graph = discover(root, &["old", "mixed", "api"]);
    let mut plan = Plan::new(&graph, &[0, 1, 2]).unwrap();
    plan.local_edges(&mut graph);
    assert_eq!(
        chain::select(&graph, &["old".into()], &[], true).unwrap().0,
        vec![0]
    );
    assert_eq!(
        chain::select(&graph, &["mixed".into()], &[], true)
            .unwrap()
            .0,
        vec![1, 2]
    );
    let edits = plan.edits([&graph.crates[2]]).unwrap();
    plan.apply(&edits).unwrap();
    let text = read(&manifest).unwrap();
    assert!(text.contains("legacy = { package = 'api', version = '1' }"));
    assert_eq!(text.matches("=2.3.0").count(), 2);
}
