//! HYPERFORGE-65: the daemon's door. A browser applies no same-origin rule to
//! a WebSocket, so any page open on this machine could open
//! `ws://127.0.0.1:<port>/` and call every method; and a name an attacker
//! points at 127.0.0.1 (DNS rebinding) reaches it too unless `Host` is
//! checked. The daemon names an origin no browser sends and the loopback
//! names of its port: an upgrade from a page (`Origin` set) is refused 403,
//! one naming a foreign host 421; Axon, which sends no `Origin` and a
//! loopback `Host`, is admitted and answered.
//!
//! Every test starts the real binary (`HF_BIN` names another, e.g. the
//! release build) on a free port, never 44104.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

struct Daemon {
    child: Child,
    port: u16,
    tmp: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn daemon_bin() -> PathBuf {
    std::env::var_os("HF_BIN").map_or_else(
        || PathBuf::from(env!("CARGO_BIN_EXE_hyperforge")),
        PathBuf::from,
    )
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    l.local_addr().unwrap().port()
}

/// The daemon on a free port, once it is listening. A port the kernel gave
/// out is free again the moment the probe closes it, so another process may
/// take it first: then the daemon exits naming the port, and it is started
/// again on another — never asked of whatever else answers there.
fn start_daemon() -> Daemon {
    start_with(&[])
}

fn start_with(args: &[&str]) -> Daemon {
    for _ in 0..5 {
        if let Some(d) = try_start_daemon(args) {
            return d;
        }
    }
    panic!("the daemon did not start on any of five free ports");
}

fn try_start_daemon(args: &[&str]) -> Option<Daemon> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let port = free_port();
    assert_ne!(port, 44104, "never the installed daemon's port");
    let child = Command::new(daemon_bin())
        .args(args)
        .arg("--port")
        .arg(port.to_string())
        .arg("--config-dir")
        .arg(root.join("config"))
        .arg("--state-dir")
        .arg(root.join("state"))
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("home/.config"))
        .env("XDG_STATE_HOME", root.join("home/.state"))
        .spawn()
        .unwrap();
    let mut d = Daemon { child, port, tmp };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if d.child.try_wait().unwrap().is_some() {
            return None;
        }
        // An answered upgrade, not a bare connect: a connect to a port in
        // the ephemeral range can meet itself (TCP simultaneous open) before
        // anything listens there.
        if status_of(&upgrade(port, &format!("127.0.0.1:{port}"), None)) == 101 {
            break;
        }
        assert!(Instant::now() < deadline, "daemon did not listen on {port}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Answering, and still ours.
    d.child.try_wait().unwrap().is_none().then_some(d)
}

/// A WebSocket upgrade with exactly these `Host` and `Origin` headers; the
/// status line answered.
fn upgrade(port: u16, host: &str, origin: Option<&str>) -> String {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return String::new();
    };
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut req = format!(
        "GET / HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    );
    if let Some(o) = origin {
        req.push_str(&format!("Origin: {o}\r\n"));
    }
    req.push_str("\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    while !buf.windows(2).any(|w| w == b"\r\n") {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    text.lines().next().unwrap_or("").to_string()
}

fn status_of(line: &str) -> u16 {
    line.split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

#[test]
fn an_upgrade_from_a_page_is_refused() {
    let d = start_daemon();
    let host = format!("127.0.0.1:{}", d.port);
    let line = upgrade(d.port, &host, Some("https://evil.example"));
    assert_eq!(
        status_of(&line),
        403,
        "Origin https://evil.example, Host {host}: {line}"
    );
    // `null`, from a sandboxed frame or a file:// page, is a page too.
    let line = upgrade(d.port, &host, Some("null"));
    assert_eq!(status_of(&line), 403, "Origin null, Host {host}: {line}");
}

#[test]
fn an_upgrade_naming_a_foreign_host_is_refused() {
    let d = start_daemon();
    let host = format!("attacker.example:{}", d.port);
    let line = upgrade(d.port, &host, None);
    assert_eq!(status_of(&line), 421, "no Origin, Host {host}: {line}");
    // The planner's curl: a page whose name rebinds to 127.0.0.1.
    let line = upgrade(d.port, &host, Some("https://evil.example"));
    assert!(
        matches!(status_of(&line), 403 | 421),
        "Origin https://evil.example, Host {host}: {line}"
    );
    // Another port's name is another listener's.
    let host = format!("127.0.0.1:{}", d.port.wrapping_add(1));
    let line = upgrade(d.port, &host, None);
    assert_eq!(status_of(&line), 421, "no Origin, Host {host}: {line}");
}

#[test]
fn an_upgrade_with_no_origin_and_a_loopback_host_is_admitted() {
    let d = start_daemon();
    for host in [
        format!("127.0.0.1:{}", d.port),
        format!("localhost:{}", d.port),
    ] {
        let line = upgrade(d.port, &host, None);
        assert_eq!(status_of(&line), 101, "no Origin, Host {host}: {line}");
    }
}

/// `hyperforge status` over a socket that names `name:<port>` as its host.
async fn status_over(name: &str, port: u16) -> Value {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{name}:{port}"))
        .await
        .unwrap_or_else(|e| panic!("connect {name}:{port}: {e:?}"));
    layers_call(&mut ws, 1, "hyperforge.status").await
}

#[tokio::test]
async fn a_method_answers_over_loopback_names() {
    let d = start_daemon();
    for name in ["127.0.0.1", "localhost"] {
        let v = status_over(name, d.port).await;
        assert!(v.to_string().contains("version"), "{name}: {v}");
    }
}

type LayersSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn layers_frame(ws: &mut LayersSocket) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(20), ws.next())
        .await
        .expect("no Layers answer")
        .expect("Layers socket closed")
        .unwrap();
    let Message::Text(text) = frame else {
        panic!("expected a Layers text frame, got {frame:?}");
    };
    serde_json::from_str(&text).unwrap()
}

/// Open a single-item call. The open grants one item, and the extra credit
/// lets a streaming method advance to its end after yielding that item.
async fn layers_call(ws: &mut LayersSocket, id: u32, method: &str) -> Value {
    for frame in [json!([id, 1, [method, {}]]), json!([id, 6, 1])] {
        ws.send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
    }
    // The server sends its hello before the first reply.
    if id == 1 {
        let hello = layers_frame(ws).await;
        assert_eq!(hello[0], 0, "{hello}");
        assert_eq!(hello[1], 0, "{hello}");
        assert!(hello[2]["interface"].is_string(), "{hello}");
    }
    let item = layers_frame(ws).await;
    let Some([call, value]) = item.as_array().map(Vec::as_slice) else {
        panic!("expected one item for {method}, got {item}");
    };
    assert_eq!(call, id, "{method}: {item}");
    assert_eq!(
        layers_frame(ws).await,
        json!([id]),
        "{method} did not end cleanly"
    );
    value.clone()
}

/// Native clients can opt to wait for the server's interface before making
/// any calls. The same admission rules apply on this listener.
#[tokio::test]
async fn layers_only_greets_client_before_first_call() {
    let d = start_with(&["--layers-only"]);
    let host = format!("127.0.0.1:{}", d.port);
    assert_eq!(
        status_of(&upgrade(d.port, &host, Some("https://evil.example"))),
        403
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{host}/"))
        .await
        .unwrap();
    let hello = layers_frame(&mut ws).await;
    assert_eq!(hello[0], 0);
    assert_eq!(hello[1], 0);
    assert_eq!(
        hello[2]["interface"],
        layers_call(&mut ws, 2, "hyperforge._hash").await
    );
    assert_eq!(
        layers_call(&mut ws, 3, "hyperforge.status").await["type"],
        "status"
    );
}

/// Check every fixed operation and parameter against the source activation
/// without invoking any operation that could change the user's state.
#[tokio::test]
async fn layers_discovery_matches_the_service() {
    use plexus_ir::Ir;
    let d = start_daemon();
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{}", d.port))
        .await
        .unwrap();
    let tree = layers_call(&mut ws, 1, "_tree").await;
    let expected: Value = serde_json::from_str(include_str!("support/operations.json")).unwrap();
    for (id, (place, _)) in (2..).zip(
        expected
            .as_object()
            .unwrap()
            .iter()
            .filter(|(key, _)| key.as_str() != "hyperforge.ci.pipeline"),
    ) {
        let entry = tree
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["place"] == place.as_str())
            .unwrap();
        let value = layers_call(&mut ws, id, &format!("{place}._ir")).await;
        let ir = Ir::read(&value.to_string()).unwrap();
        assert_eq!(entry["hash"], ir.hash());
        check_contract(place, &ir);
    }
}

// Frozen method and flag inventory from the deployed pre-migration daemon.
// This checks the new IR independently of the code generating it.
fn check_contract(place: &str, ir: &plexus_ir::Ir) {
    use plexus_ir::{Returns, Ty};
    let expected: Value = serde_json::from_str(include_str!("support/operations.json")).unwrap();
    let methods = &expected[place];
    assert!(ir
        .methods
        .iter()
        .any(|op| op.name == "schema" && op.params.iter().any(|p| p.name == "method")));
    assert!(ir.types.iter().any(|t| t.name == "event-kind"
        && matches!(&t.shape,plexus_ir::Shape::Enum(tags) if !tags.is_empty())));
    for (name, fields) in methods.as_object().unwrap() {
        let op = ir
            .methods
            .iter()
            .find(|op| op.name == *name)
            .unwrap_or_else(|| panic!("missing {place}.{name}"));
        assert_eq!(op.returns, Returns::Stream(Ty::Named("event".into())));
        let mut params: Vec<_> = op.params.iter().map(|p| p.name.clone()).collect();
        params.sort();
        assert_eq!(json!(params), *fields, "{place}.{name}");
    }
}

#[tokio::test]
async fn layers_connections_share_one_guarded_port() {
    let d = start_daemon();
    let host = format!("127.0.0.1:{}", d.port);
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{host}/"))
        .await
        .unwrap();
    let tree = layers_call(&mut ws, 1, "_tree").await;
    let places = tree.as_array().expect("Layers activation tree");
    assert!(places.iter().any(|p| p["place"] == "hyperforge"), "{tree}");
    let build = places
        .iter()
        .find(|p| p["place"] == "hyperforge.build")
        .expect("build activation");
    let ir = layers_call(&mut ws, 2, "hyperforge.build._ir").await;
    assert!(build["hash"].is_string(), "{build}");
    assert_eq!(ir["hash"], build["hash"]);
    assert!(ir["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["name"] == "publish"));

    // Keep the Layers connection open while a second client calls status.
    let other = status_over("127.0.0.1", d.port).await;
    let status = layers_call(&mut ws, 3, "hyperforge.status").await;
    assert_eq!(status["type"], "status", "{status}");
    assert!(status["version"].is_string(), "{status}");
    assert_eq!(status, other, "{other}");

    // Both clients upgrade here. Reject a page or a rebound host before
    // reading a first frame, even after successful calls on this listener.
    assert_eq!(
        status_of(&upgrade(d.port, &host, Some("https://evil.example"))),
        403
    );
    let foreign = format!("attacker.example:{}", d.port);
    assert_eq!(status_of(&upgrade(d.port, &foreign, None)), 421);
}

/// A generated client for the declared pipeline child must bind to any
/// registered instance. Names are address keys, even when they look like
/// another activation's name.
#[tokio::test]
async fn selected_pipelines_share_the_declared_interface() {
    use std::fmt::Write as _;

    let d = start_daemon();
    let repo = d.tmp.path().join("sample");
    std::fs::create_dir_all(repo.join(".hyperforge")).unwrap();
    let names = ["QA-1", "ci", "123"];
    let mut declaration = String::new();
    for name in names {
        writeln!(
            declaration,
            "[[pipeline]]\nname='{name}'\n[[pipeline.stage]]\nname='check'\nrun='true'"
        )
        .unwrap();
    }
    std::fs::write(repo.join(".hyperforge/pipelines.toml"), declaration).unwrap();
    std::fs::write(
        d.tmp.path().join("config/ci.yaml"),
        json!({"repos": [repo]}).to_string(),
    )
    .unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{}", d.port))
        .await
        .unwrap();
    let parent = layers_call(&mut ws, 1, "hyperforge.ci._ir").await;
    let ir = plexus_ir::Ir::read(&parent.to_string()).unwrap();
    let child = ir.children.iter().find(|c| c.name == "pipeline").unwrap();
    assert_eq!(child.keys[0].name, "name");
    let mut hash = None;
    for (id, name) in (2..).step_by(2).zip(names) {
        let at = format!("hyperforge.ci.pipeline[name={name}]");
        let value = layers_call(&mut ws, id, &format!("{at}._ir")).await;
        let selected = plexus_ir::Ir::read(&value.to_string()).unwrap();
        assert_eq!(selected.activation, child.activation);
        check_contract("hyperforge.ci.pipeline", &selected);
        assert_eq!(
            hash.get_or_insert_with(|| selected.hash()),
            &selected.hash()
        );
        let pipeline = layers_call(&mut ws, id + 1, &format!("{at}.describe")).await;
        assert_eq!(pipeline["name"], name);
    }
}

/// Direct callers can bypass Axon's CLI checks. A rejected write must not
/// mutate the store, and a stream cancelled at its credit boundary must
/// leave the rest of that connection usable.
#[tokio::test]
async fn layers_rejects_bad_writes_and_honors_cancellation() {
    let d = start_daemon();
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{}", d.port))
        .await
        .unwrap();
    let _ = layers_call(&mut ws, 1, "hyperforge._hash").await;
    for (id, request) in [
        (
            2,
            r#"[2,1,["hyperforge.secrets.set",{"key":"secrets://test","value":"sample","extra":true}]]"#,
        ),
        (
            3,
            r#"[3,1,["hyperforge.secrets.set",{"key":"secrets://test","value":"one","value":"two"}]]"#,
        ),
        (
            4,
            r#"[4,1,["hyperforge.build.publish",{"name":"none","execute":"true"}]]"#,
        ),
        (
            5,
            r#"[5,1,["hyperforge.build.publish",{"name":"none","sync_patches":true}]]"#,
        ),
        (
            6,
            r#"[6,1,["hyperforge.build.publish",{"name":"none","execute":false,"execute":true}]]"#,
        ),
        (7, r#"[7,1,["hyperforge.secrets.set",[]]]"#),
    ] {
        ws.send(Message::Text(request.into())).await.unwrap();
        let response = layers_frame(&mut ws).await;
        assert_eq!(response[0], id, "{response}");
        assert_eq!(response[1], 4, "{response}");
        assert_eq!(response[2]["code"], "invalid-params", "{response}");
        assert!(!response.to_string().contains("sample"));
    }
    assert!(!d.tmp.path().join("config/secrets.yaml").exists());

    // The open allows just one of five items. Another call must still run.
    ws.send(Message::Text(r#"[8,1,["hyperforge.begin"]]"#.into()))
        .await
        .unwrap();
    let first = layers_frame(&mut ws).await;
    assert_eq!(first[0], 8);
    assert_eq!(first[1]["type"], "begin_next_step");
    let _ = layers_call(&mut ws, 9, "hyperforge.status").await;
    for frame in ["[8,5,null]", "[8,6,10]"] {
        ws.send(Message::Text(frame.into())).await.unwrap();
    }
    // The cancelled call has released its ID, even after a late credit.
    let _ = layers_call(&mut ws, 8, "hyperforge.status").await;
}

#[test]
fn axon_status_answers() {
    let d = start_daemon();
    let ran = Command::new("axon")
        .args(["-j", "-P", &d.port.to_string(), "hyperforge", "status"])
        .output()
        .unwrap();
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let status: Value = serde_json::from_slice(&ran.stdout).unwrap();
    assert_eq!(status["type"], "status");
}

#[tokio::test]
async fn layers_status_answers_while_foreach_waits_on_the_same_socket() {
    use std::fs;
    use tokio::time::{sleep, timeout};

    let d = start_daemon();
    let root = d.tmp.path().join("workspace");
    let member = root.join("member");
    let config = d.tmp.path().join("config/workspaces");
    fs::create_dir_all(&member).unwrap();
    fs::create_dir_all(&config).unwrap();
    let workspace = json!({"name": "local", "path": root, "repos": ["demo/member"]});
    fs::write(config.join("local.yaml"), workspace.to_string()).unwrap();

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{}", d.port))
        .await
        .unwrap();
    let _ = layers_call(&mut ws, 1, "hyperforge._hash").await;
    let cmd = r#"
        : > started
        i=0
        while [ ! -f release ]; do
            [ "$i" -lt 200 ] || exit 124
            i=$((i + 1))
            sleep 0.05
        done
        printf finished
    "#;
    let open = json!([2, 1, ["hyperforge.build.foreach", {"name": "local", "cmd": cmd}]]);
    for frame in [open, json!([2, 6, 2])] {
        ws.send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
    }
    timeout(Duration::from_secs(5), async {
        while !member.join("started").is_file() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("foreach did not start in the workspace member");

    let status = timeout(
        Duration::from_secs(5),
        layers_call(&mut ws, 3, "hyperforge.status"),
    )
    .await;
    fs::write(member.join("release"), b"").unwrap();
    assert_eq!(status.expect("foreach blocked status")["type"], "status");

    let output = layers_frame(&mut ws).await;
    assert_eq!(output[0], 2, "{output}");
    assert_eq!(output[1]["type"], "exec_output");
    assert_eq!(output[1]["exit_code"], 0, "{output}");
    assert_eq!(output[1]["stdout"], "finished");
    assert_eq!(
        layers_frame(&mut ws).await,
        json!([2, {"type": "exec_summary", "name": "local", "total": 1, "ok": 1, "errored": 0}])
    );
    assert_eq!(layers_frame(&mut ws).await, json!([2]));
}
