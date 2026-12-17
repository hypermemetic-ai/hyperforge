#!/usr/bin/env python3
"""Build the default Rust products of trusted local Hyperforge workspaces."""
import argparse
from collections import Counter
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import mkdtemp

import yaml

TARGET = "wasm32-unknown-unknown"
STATES = ("pass", "partial", "failed", "unknown", "skipped")
LIBS = {"lib", "rlib", "cdylib", "dylib", "staticlib"}


def run(args, cwd, timeout=60):
    env = os.environ.copy()
    env.pop("HF_OUTPUTS", None)
    return subprocess.run(args, cwd=cwd, env=env, text=True, errors="replace",
                          capture_output=True, timeout=timeout, check=False)


def summary(rows):
    states = {row["status"] for row in rows} - {"skipped"}
    if not states:
        return "skipped"
    if "pass" in states:
        return "pass" if len(states) == 1 else "partial"
    return "unknown" if "unknown" in states else "failed"


def artifact_kind(result, package_id):
    for line in result.stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if not isinstance(event, dict):
            continue
        if event.get("reason") != "compiler-artifact" or event.get("package_id") != package_id:
            continue
        for filename in event["filenames"]:
            if filename.endswith(".wasm"):
                with open(filename, "rb") as module:
                    if module.read(4) == b"\0asm":
                        return "wasm"
    return "library"


def diagnostic(result):
    # Prefer compiler diagnostics to Cargo's final "could not compile".
    errors = []
    for line in result.stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if not isinstance(event, dict):
            continue
        if event.get("reason") == "compiler-message" and event["message"]["level"] == "error":
            msg = event["message"]
            errors.append(event["target"]["name"] + ": " + msg["message"])
    message = result.stderr.strip()
    first = next((s for s in message.splitlines() if s.startswith("error")), message[:200])
    if any("can't find crate for" in e or "linker" in e and "not found" in e for e in errors):
        return "unknown", errors[0]
    if errors:
        return "failed", errors[0]
    if re.search(r"lock file|lockfile|no matching package|failed to (download|get |load|select|fetch)|"
                 r"offline mode|not installed|No space left|Permission denied|failed to read|"
                 r"could not execute|failed to parse|No such file|SIGKILL", message, re.I):
        return "unknown", next((s for s in message.splitlines() if "failed to find tool" in s), first)
    # A failed build script can also indicate missing host tools.
    return ("failed" if "could not compile" in message else "unknown"), first


def products(package):
    for target in package["targets"]:
        kinds = set(target["kind"])
        if kinds & LIBS:
            yield ["--lib"], target
        elif "bin" in kinds:
            yield ["--bin", target["name"]], target


def inspect_repo(repo, output, timeout):
    rows = []
    seen = set()

    def record(status, reason="", **info):
        rows.append(dict(status=status, reason=" ".join(reason.split())[:320], **info))

    if not (repo / ".git").exists():
        record("unknown", "checkout missing")
        return rows
    files = run(["git", "ls-files", "-z", "--", "Cargo.toml", "*/Cargo.toml"], repo)
    if files.returncode:
        record("unknown", files.stderr)
        return rows
    for name in sorted(filter(None, files.stdout.split("\0")), key=lambda x: x.count("/")):
        manifest = repo / name
        if manifest.resolve() in seen:
            continue
        if not manifest.is_file() or not manifest.resolve().is_relative_to(repo):
            record("unknown", "missing or external manifest", manifest=name)
            continue
        try:
            meta = run(["cargo", "metadata", "--no-deps", "--format-version=1",
                        "--locked", "--offline", "--manifest-path", str(manifest)], repo)
        except subprocess.TimeoutExpired:
            record("unknown", "metadata timed out", manifest=name)
            continue
        if meta.returncode:
            record("unknown", meta.stderr, manifest=name)
            continue
        for pkg in json.loads(meta.stdout)["packages"]:
            path = Path(pkg["manifest_path"]).resolve()
            if path in seen or not path.is_relative_to(repo):
                continue
            seen.add(path)
            info = dict(manifest=str(path.relative_to(repo)), package=pkg["name"])
            targets = list(products(pkg))
            if not targets:
                record("skipped", "no library or executable (e.g. host proc macro)", **info)
            for flags, target in targets:
                args = ["cargo", "build", "--offline", "--locked", "--target", TARGET,
                        "--message-format=json", "--manifest-path", str(path),
                        "--package", pkg["name"], *flags]
                detail = dict(info, target=target["name"], kind=target["kind"], command=args)
                try:
                    result = run(args, repo, timeout)
                except subprocess.TimeoutExpired:
                    record("unknown", "build timed out", **detail)
                    continue
                if result.returncode:
                    if "requires the features" in result.stderr or "requires the feature" in result.stderr:
                        record("skipped", "requires explicit features", **detail)
                        continue
                    status, reason = diagnostic(result)
                    log = str(len(rows)) + ".log"
                    output.mkdir(parents=True, exist_ok=True)
                    (output / log).write_text(result.stderr + "\n" + result.stdout)
                    record(status, reason, log=str(output / log), **detail)
                else:
                    record("pass", artifact=artifact_kind(result, pkg["id"]), **detail)
    if not rows:
        record("skipped", "no tracked Cargo products")
    return rows


def check_target():
    result = run(["rustc", "--print", "target-libdir", "--target", TARGET], ".")
    if result.returncode or not list(Path(result.stdout.strip()).glob("libcore-*.rlib")):
        sys.exit("Install the browser target with rustup target add " + TARGET)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workspace", nargs="*", default=os.getenv("HF_WASM_WORKSPACES", "hypermemetic").split())
    parser.add_argument("--timeout", type=int, default=300)
    parser.add_argument("--out", type=Path, default=Path("target/wasm-compat"))
    options = parser.parse_args()
    check_target()
    llvm = Path.home()/".local"/"opt"/"wasm-llvm"/"bin"
    if (llvm/"clang").exists():
        os.environ.setdefault("CC_wasm32_unknown_unknown", str(llvm/"clang"))
        os.environ.setdefault("AR_wasm32_unknown_unknown", str(llvm/"llvm-ar"))
    config = Path(os.environ.get("HF_CONFIG", Path(os.getenv("XDG_CONFIG_HOME", Path.home()/".config"))/"hyperforge"))
    options.out.mkdir(parents=True, exist_ok=True)
    output = Path(mkdtemp(prefix="scan-", dir=options.out.resolve()))
    cache = options.out.resolve() / "cargo"
    os.environ.update(CARGO_TARGET_DIR=str(cache), CARGO_BUILD_BUILD_DIR=str(cache/"build"),
                      CARGO_PROFILE_DEV_DEBUG="0", CARGO_INCREMENTAL="0")
    os.environ.setdefault("CARGO_BUILD_JOBS", "8")
    report = dict(target=TARGET, rustc=run(["rustc", "-V"], ".").stdout.strip(),
                  started=datetime.now(timezone.utc).isoformat(), repositories=[])
    for ws in dict.fromkeys(options.workspace):
        if not re.fullmatch(r"[\w.-]+", ws):
            sys.exit("Invalid workspace name")
        data = yaml.safe_load((config/"workspaces"/(ws+".yaml")).read_text())
        root = Path(data["path"]).expanduser().resolve()
        for entry in data.get("repos", []):
            folder = entry.split("/")[-1] if isinstance(entry, str) else entry["dir"]
            repo = (root/folder).resolve()
            if not repo.is_relative_to(root) or repo == root:
                sys.exit(f"Invalid checkout path {folder}")
            revision = run(["git", "rev-parse", "HEAD"], repo).stdout.strip() if (repo/".git").exists() else ""
            dirty = bool(run(["git", "status", "--porcelain"], repo).stdout) if revision else None
            print(f"Checking {ws}/{folder} {revision[:9]}", flush=True)
            rows = inspect_repo(repo, output/str(len(report["repositories"])), options.timeout)
            state = summary(rows)
            report["repositories"].append(dict(workspace=ws, repo=folder, revision=revision, dirty=dirty,
                                               status=state, products=rows))
            print(f"{state:8} {ws}/{folder} " + ", ".join(
                f"{r.get('package',r.get('manifest','-'))}={r['status']}" for r in rows), flush=True)
            for row in rows:
                label = row.get("target", row.get("manifest", "-"))
                print(f"  {label} {row['status']} {row.get('artifact', row['reason'])}", flush=True)
            (output/"report.json").write_text(json.dumps(report, indent=2)+"\n")
    counts = Counter(r["status"] for r in report["repositories"])
    if not counts or not counts["pass"] + counts["partial"] + counts["failed"]:
        sys.exit("No conclusive builds. Check workspace configuration and Cargo dependencies.")
    values = dict(report=str(output/"report.json"), **{key: counts[key] for key in STATES})
    for key, value in values.items():
        print(f"{key}={value}")
    if "HF_OUTPUTS" in os.environ:
        with open(os.environ["HF_OUTPUTS"], "a") as outputs:
            for key, value in values.items():
                print(f"{key}={value}", file=outputs)


if __name__ == "__main__":
    main()
