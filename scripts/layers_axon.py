#!/usr/bin/env python3
"""HYPERFORGE-70. Run HF_BIN=target/debug/hyperforge python3 scripts/layers_axon.py.

Requires Python 3.11+, Git, Axon and Synapse. AXON_BIN and SYNAPSE_BIN can
select specific clients. Only a new daemon with disposable state is used.
"""

import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time
import tomllib


REPOS = ("app", "runtime", "tool", "tool-x", "tool-y")
ORDER = ["hf70-runtime", "hf70-app"]
STEP = """[publish]
dry_run = '''
set -eu
echo "$HF_PUBLISH_CRATES" >> ../checks
echo scratch > Cargo.lock
if test -e ../pause; then
    echo ready > ../paused
    while test -e ../pause; do sleep 0.1; done
fi
test ! -e ../fail-check
'''
execute = '''
set -eu
test -z "${CARGO_REGISTRY_TOKEN:-}"
git show HEAD:Cargo.toml | cmp Cargo.toml -
echo "$HF_PUBLISH_CRATES" >> ../uploads
cp "../rows/$HF_PUBLISH_CRATES" "../index/hf/70/$HF_PUBLISH_CRATES"
'''
"""


def binary(name):
    path = shutil.which(name)
    if not path:
        raise SystemExit(f"Missing executable {name}")
    return Path(path).absolute()


def isolated(root):
    # No inherited credentials, helpers, user config or native upload tool.
    tools = root / "bin"
    tools.mkdir()
    for name in ("git", "sh", "cp", "cmp", "sleep"):
        (tools / name).symlink_to(binary(name))
    home = root / "home"
    home.mkdir(mode=0o700)
    return dict(
        HOME=home, PATH=str(tools), LC_ALL="C.UTF-8", TMPDIR=root,
        XDG_CACHE_HOME=home / "cache", XDG_CONFIG_HOME=home / "config",
        XDG_STATE_HOME=home / "state", XDG_RUNTIME_DIR=home,
        GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
        GIT_TERMINAL_PROMPT="0", GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
        GIT_AUTHOR_EMAIL="fixture@example.test", GIT_COMMITTER_EMAIL="fixture@example.test",
        CARGO_HOME=home / "cargo", CARGO_NET_OFFLINE="true", SYNAPSE_NO_HOLD="1",
        HYPERFORGE_CRATES_INDEX=f"file://{root}/ws/index",
        HYPERFORGE_CRATES_DL=f"file://{root}/ws/dl",
    )


def run(env, cwd, *args, exit_code=0):
    result = subprocess.run(args, env=env, cwd=cwd, capture_output=True, text=True,
                            stdin=subprocess.DEVNULL, timeout=30)
    assert result.returncode == exit_code, (args, result.returncode, result.stdout, result.stderr)
    return result


def fixture(root, env):
    ws = root / "ws"
    (ws / "rows").mkdir(parents=True)
    # Any registry read during offline planning will get NotADirectory.
    (ws / "index").write_text("offline")
    entries = "".join(f"- o/{repo}\n" for repo in REPOS)
    config = root / "config/workspaces"
    config.mkdir(parents=True)
    (config / "acceptance.yaml").write_text(
        f"name: acceptance\npath: {json.dumps(str(ws))}\nrepos:\n{entries}"
    )
    broken = root / "broken"
    (config / "broken.yaml").write_text(
        f"name: broken\npath: {json.dumps(str(broken))}\nrepos:\n- o/alpha\n- o/beta\n"
    )
    for member in ("alpha", "beta"):
        (broken / member).mkdir(parents=True)
        (broken / member / "Cargo.toml").write_text("[package\n")
    for repo in REPOS:
        path = ws / repo
        (path / "src").mkdir(parents=True)
        (path / "src/lib.rs").touch()
        (path / ".hyperforge").mkdir()
        (path / ".hyperforge/config.toml").write_text(STEP)
        if repo == "app":
            (path / ".hyperforge/pipelines.toml").write_text(
                "[[pipeline]]\nname = 'trial-example'\n[[pipeline.stage]]\n"
                "name = 'build'\ntrigger = 'auto'\nrun = 'true'\n"
                "[[pipeline.stage]]\nname = 'reject'\nneeds = ['build']\nrun = 'exit 7'\n"
            )
        name = f"hf70-{repo}"
        manifest = f"[package]\nname = '{name}'\nversion = '1.2.3'\nedition = '2021'\n"
        if repo == "tool":
            manifest += "publish = false\n"
        if repo in ("app", "tool"):
            manifest += "[dependencies]\nrt = {package = 'hf70-runtime', path = '../runtime'}\n"
        (path / "Cargo.toml").write_text(manifest)
        row = dict(name=name, vers="1.2.3", yanked=False)
        (ws / "rows" / name).write_text(json.dumps(row) + "\n")
        run(env, path, "git", "init", "-q", "-b", "main")
        run(env, path, "git", "add", ".")
        run(env, path, "git", "commit", "-qm", "fixture")
    return ws


def snapshot(ws, env):
    return {
        repo: (
            (ws / repo / "Cargo.toml").read_bytes(),
            run(env, ws / repo, "git", "show-ref").stdout,
            run(env, ws / repo, "git", "status", "--porcelain").stdout,
        )
        for repo in REPOS
    }


def failure_reports(cli):
    # The original service event belongs in failure.data, never on stdout.
    rows, failure = cli("bootstrap", "--dry-run", "true", place="orgs", error="bootstrap_failed")
    assert not rows and failure["data"] == dict(
        type="bootstrap_failed", stage="org_create", message="missing required parameter 'name'"
    ), failure
    rows, failure = cli("migrate", "--org", "missing", "--name", "demo", "--to", "github/target",
                        "--dry-run", "true", place="repos", error="migrate_failed")
    assert not rows and failure["data"] == dict(
        type="migrate_failed", stage="precheck", ref=dict(org="missing", name="demo"),
        message="source org 'missing' not configured",
    ), failure

    # Keep both member diagnostics while streaming the final aggregate as a report.
    rows, failure = cli("check_manifests", "--name", "broken", error="manifest_parse_error")
    errors = failure["data"]["errors"]
    assert len(errors) == 2, errors
    for member, entry in zip(("alpha", "beta"), errors):
        assert entry["type"] == "error" and entry["code"] == "manifest_parse_error", entry
        assert f"o/{member}:" in entry["message"] and f"/{member}/Cargo.toml" in entry["message"], entry
    assert rows == [dict(type="validate_failed", name="broken", total=2, failed=2, skipped=0)], rows
    rows, failure = cli("foreach", "--name", "broken", "--cmd", "echo sample; exit 7",
                        error="exec_failed")
    assert [e["type"] for e in rows] == ["exec_output", "exec_output", "exec_summary"], rows
    assert rows[-1]["errored"] == 2 and failure["data"] == {"exit_code": 7}, failure
    assert "sample" not in json.dumps(failure)
    print("Bootstrap, migration and both manifest failures preserved their diagnostics")


def exercise(root, env, daemon, port, axon, synapse):
    ws = root / "ws"
    index = ws / "index"
    before = snapshot(ws, env)
    name = ["--name", "acceptance"]
    filters = [*name, "--include", "hf70-app", "--include", "hf70-tool*",
               "--exclude", "hf70-tool-x", "--exclude", "hf70-tool-y"]
    publish = ["publish", *name, "--include", "hf70-app", "--sync-patches", "true"]

    def cli(*args, place="build", error=None):
        assert daemon.poll() is None, "daemon exited"
        result = run(env, root, axon, "-j", "-P", port, "hyperforge", place, *args,
                     exit_code=1 if error else 0)
        rows = [json.loads(line) for line in result.stdout.splitlines()]
        assert all(row["type"] != "error" for row in rows), rows
        if error:
            failure = json.loads(result.stderr)
            assert failure["code"] == error and failure["message"], failure
            return rows, failure
        return rows

    def legacy(*args):
        answer = root / "synapse.jsonl"
        run(env, root, synapse, "--no-hold", "--reconnect-for", "0", "-j", "-o", answer,
            "-P", port, "lforge-v5", "hyperforge", *args)
        wire = [json.loads(line) for line in answer.read_text().splitlines()]
        assert wire[-1]["type"] == "done" and not any(r["type"] == "error" for r in wire), wire
        return [r["content"] for r in wire if r["type"] == "data"]

    failure_reports(cli)

    # Exercise enum cases and booleans across both protocols, with no forge
    # access. This token exists only in the isolated test store.
    bootstrap = ["bootstrap", "--name", "fixture", "--provider", "github",
                 "--import-repos", "false", "--token", "synthetic-fixture-token"]
    plan = cli(*bootstrap, "--dry-run", "true", place="orgs")
    assert plan[-1]["type"] == "bootstrap_done" and not (root / "config/orgs/fixture.yaml").exists()
    saved = cli(*bootstrap, place="orgs")
    assert saved[-1]["type"] == "bootstrap_done" and "synthetic-fixture-token" not in json.dumps(saved)
    assert legacy("orgs", "list")[0]["name"] == "fixture"
    cred, = cli("set_credential", "--org", "fixture", "--key", "/tmp/fixture-only",
                "--credential-type", "ssh-key", "--dry-run", "true", place="orgs")
    assert cred["entry"]["type"] == "ssh_key" and cred["dry_run"], cred
    target = root / "prototype"
    target.mkdir()
    init = ["init", "--target-path", target, "--org", "fixture", "--repo-name", "project",
            "--forges", "github", "--forges", "codeberg"]
    config = target / ".hyperforge/config.toml"
    cli(*init, "--dry-run", "true", place="repos")
    assert not config.exists()
    cli(*init, place="repos")
    assert tomllib.loads(config.read_text())["forges"] == ["github", "codeberg"]
    print("Typed booleans, provider names, repeated forges and redacted credentials passed")

    # Resolve the same selected child before and after a registry change on the other protocol.
    repo = ws / "app"
    child = "pipeline[name=trial-example]"
    added, = legacy("ci", "add", "--path", repo)
    assert added["type"] == "repo_added" and added["pipelines"] == ["trial-example"], added
    pipeline, = cli("pipelines", place="ci")
    assert pipeline["name"] == "trial-example" and pipeline["repo"] == str(repo), pipeline
    assert pipeline["stages"][0]["name"] == "build"
    assert cli(child, "describe", place="ci") == [pipeline]
    assert cli(child, "runs", "--limit", "4294967295", place="ci") == []
    invalid = run(env, root, axon, "-j", "-P", port, "hyperforge", "ci", child,
                  "runs", "--limit", "4294967296", exit_code=2)
    assert "--limit" in invalid.stderr and "u32" in invalid.stderr, invalid.stderr
    started = cli(child, "start", "--by", "fixture", place="ci")
    assert started[0]["run"] == 1 and started[-1]["type"] == "idle", started
    rejected, error = cli(child, "trigger", "--run", "1", "--stage", "reject",
                          place="ci", error="stage_failed")
    assert error["data"] == dict(run=1, stage="reject", attempt=1), error
    assert rejected[-2]["exit_code"] == 7 and rejected[-1]["type"] == "idle", rejected
    record, = cli(child, "get", "--run", "1", place="ci")
    assert record["run"]["stages"][-1]["state"] == "failed", record
    assert cli(child, "watch", "--run", "1", "--follow", "false", place="ci")[0] == record
    removed, = legacy("ci", "remove", "--path", repo)
    assert removed["type"] == "repo_removed" and removed["pipelines"] == ["trial-example"], removed
    assert cli("pipelines", place="ci") == []
    cli(child, "describe", place="ci", error="not-found")
    print("Synapse CI registration, Axon lookup, u32 limits and removal passed")

    for method in ("publish_plan", "publish"):
        help_text = run(env, root, axon, "-P", port, "hyperforge", "build", method, "--help").stdout
        flags = ["--name", "--include", "--exclude", "--closure"]
        if method == "publish":
            flags += ["--execute", "--sync-patches", "--wait-for-rate-limit"]
        assert all(flag in help_text.split() for flag in flags), help_text

    plan = cli("publish_plan", *filters)
    synapse_plan = legacy("build", "publish_plan", *filters)
    assert plan == synapse_plan, (plan, synapse_plan)
    planned = [(r["name"], r["action"]) for r in plan if r["type"] == "publish_planned"]
    assert planned == [("hf70-runtime", "candidate"), ("hf70-app", "candidate"),
                       ("hf70-tool", "private")], planned
    pins = [r for r in plan if r["type"] == "requirement_bumped"]
    assert {Path(r["manifest"]) for r in pins} == {ws / r / "Cargo.toml" for r in ("app", "tool")}
    assert all(r["dry_run"] and r["new"] == "=1.2.3" for r in pins), pins
    cli("publish_plan", *name, "--include", "hf70-missing", error="validation")
    cli(*publish, "--closure", "false", error="validation")
    assert snapshot(ws, env) == before and index.read_text() == "offline"
    assert not (ws / "checks").exists() and not (ws / "uploads").exists()
    print(f"Axon and Synapse matched on port {port} for all {len(plan)} plan events")

    index.unlink()
    rows = index / "hf/70"
    rows.mkdir(parents=True)
    dry = cli(*publish)[-1]
    assert dry["type"] == "publish_summary" and not dry["execute"] and dry["verified"] == 2, dry
    assert (ws / "checks").read_text().splitlines() == ORDER and snapshot(ws, env) == before
    execute = [*publish, "--execute", "true"]
    cli("publish", *name, "--wait-for-rate-limit", "true", error="validation")
    # Drop the original caller in a staged rehearsal. A fresh caller can
    # inspect and stop it without starting a competing publish or upload.
    pause = ws / "pause"
    pause.touch()
    caller = subprocess.Popen([axon, "-j", "-P", port, "hyperforge", "build", *execute],
                              cwd=root, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 15
        while not (ws / "paused").exists():
            assert caller.poll() is None and time.monotonic() < deadline, "never entered rehearsal"
            time.sleep(0.05)
        caller.terminate()
        caller.wait(timeout=5)
        active, = cli("publish_status", *name)
        assert active["state"] == "rehearsing" and active["current"] == ORDER[:1], active
        assert active["execute"] and not active["stop_requested"] and active["published"] == []
        assert legacy("build", "publish_status", *name) == [active]
        cli(*publish, error="publish_busy")
        cli("publish_stop", *name, "--run", "stale", error="publish_stop")
        stopping, = cli("publish_stop", *name, "--run", active["run"])
        assert stopping["stop_requested"], stopping
    finally:
        pause.unlink()
        if caller.poll() is None:
            caller.terminate()
            caller.wait(timeout=5)
    deadline = time.monotonic() + 10
    while True:
        stopped, = cli("publish_status", *name)
        if stopped["state"] == "stopped":
            break
        assert time.monotonic() < deadline, stopped
        time.sleep(0.05)
    assert stopped["published"] == [] and snapshot(ws, env) == before
    assert not (ws / "uploads").exists() and not (ws / "runtime/Cargo.lock").exists()
    cli("publish_stop", *name, "--run", active["run"], error="publish_stop")
    print("Disconnected Axon, checked the live run via both clients, refused overlap and stopped safely")
    (ws / "fail-check").touch()
    cli(*execute, error="dry_run_failed")
    failed, = cli("publish_status", *name)
    assert failed["state"] == "failed" and failed["failure_code"] == "dry_run_failed", failed
    assert snapshot(ws, env) == before and not (ws / "uploads").exists() and not list(rows.iterdir())
    (ws / "fail-check").unlink()

    done = cli(*execute)[-1]
    assert done["type"] == "publish_summary" and done["execute"] and done["published"] == ORDER, done
    finished, = cli("publish_status", *name)
    assert finished["state"] == "complete" and finished["published"] == ORDER, finished
    assert finished["verified"] == 2 and finished["run"] != active["run"] and not finished["stop_requested"]
    assert sorted(p.name for p in rows.iterdir()) == sorted(ORDER)
    after = snapshot(ws, env)
    for repo in ("app", "tool"):
        dep = tomllib.loads(after[repo][0].decode())["dependencies"]["rt"]
        assert dep == dict(package="hf70-runtime", path="../runtime", version="=1.2.3"), dep
    assert after["app"][2] == "" and after["tool"][1] == before["tool"][1]
    assert after["tool"][2] == " M Cargo.toml\n"
    for repo in ("runtime", "app"):
        assert f"refs/tags/hf70-{repo}-v1.2.3" in after[repo][1]
    retry = cli(*execute)[-1]
    assert retry["type"] == "publish_summary" and retry["skipped"] == 2 and retry["published"] == [], retry
    assert snapshot(ws, env) == after and (ws / "uploads").read_text().splitlines() == ORDER
    print("Rehearsal, failure rollback, two simulated uploads and idempotent retry passed")


def main():
    if not __debug__ or not os.getenv("HF_BIN"):
        raise SystemExit("Use HF_BIN=/path/to/hyperforge python3 scripts/layers_axon.py without -O")
    hf = binary(os.environ["HF_BIN"])
    axon = binary(os.getenv("AXON_BIN", "axon"))
    synapse = binary(os.getenv("SYNAPSE_BIN", "synapse"))
    with tempfile.TemporaryDirectory(prefix="hf70-") as private:
        root = Path(private).resolve()
        env = isolated(root)
        fixture(root, env)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        assert port != 44104
        command = [hf, "--port", str(port), "--config-dir", root / "config",
                   "--state-dir", root / "state"]
        daemon = subprocess.Popen(command, cwd=root, env=env, stdin=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 20
            while daemon.poll() is None and time.monotonic() < deadline:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=1):
                        break
                except OSError:
                    time.sleep(0.05)
            else:
                raise RuntimeError(f"Hyperforge did not start on port {port}")
            exercise(root, env, daemon, str(port), axon, synapse)
        finally:
            daemon.terminate()
            daemon.wait(timeout=10)


if __name__ == "__main__":
    main()
