"""Offline end-to-end inventory tests on disposable Git checkouts."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import yaml

import wasm_compat as scanner


class Inventory(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.repo = self.root / "demo"
        self.repo.mkdir()
        self.git("init", "-q")
        (self.root / "workspaces").mkdir()
        config = {"path": str(self.root), "repos": [{"ref": "org/demo", "dir": "demo"}, "org/missing"]}
        (self.root / "workspaces/test.yaml").write_text(yaml.safe_dump(config))

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.repo, check=True)

    def scan(self, expected=0):
        self.git("add", ".")
        outputs = self.root / "outputs"
        env = dict(os.environ, HF_CONFIG=str(self.root), HF_OUTPUTS=str(outputs))
        result = subprocess.run([sys.executable, str(Path(scanner.__file__).resolve()), "test"],
                                cwd=self.root, env=env, text=True, capture_output=True)
        self.assertEqual(result.returncode, expected, result.stderr + result.stdout)
        report = next(self.root.glob("target/wasm-compat/scan-*/report.json"))
        if not expected:
            self.assertIn("report=" + str(report), outputs.read_text())
        demo, missing = json.loads(report.read_text())["repositories"]
        self.assertEqual(missing["status"], "unknown")
        return demo

    def test_mixed_workspace(self):
        (self.repo / "Cargo.toml").write_text('[workspace]\nmembers=["portable","browser","native","macrohost"]\nresolver="2"')
        for name, kind, code in [
            ("portable", "", "pub fn add(a:u32,b:u32)->u32{a+b}"),
            ("browser", 'crate-type=["cdylib"]', '#[no_mangle] pub extern "C" fn value()->u32{42}'),
            ("native", "", '#[cfg(target_arch="wasm32")] compile_error!("native only");'),
            ("macrohost", "proc-macro=true", ""),
        ]:
            path = self.repo / name
            (path / "src").mkdir(parents=True)
            (path / "src/lib.rs").write_text(code)
            (path / "Cargo.toml").write_text(
                f'[package]\nname="{name}"\nversion="0.1.0"\nedition="2021"\n[lib]\n{kind}\n')
        subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=self.repo, check=True)
        demo = self.scan()
        self.assertEqual(demo["status"], "partial")
        products = {p["package"]: p for p in demo["products"]}
        self.assertEqual(len(demo["products"]), 4)
        self.assertEqual(products["browser"]["artifact"], "wasm")
        self.assertEqual(products["portable"]["artifact"], "library")
        self.assertEqual(products["native"]["status"], "failed")
        self.assertIn("native only", products["native"]["reason"])
        self.assertEqual(products["macrohost"]["status"], "skipped")

    def test_missing_dependency(self):
        (self.repo / "Cargo.toml").write_text(
            '[package]\nname="demo"\nversion="0.1.0"\n[dependencies]\nabsent={path="../absent"}')
        (self.repo / "src").mkdir()
        (self.repo / "src/lib.rs").touch()
        self.assertEqual(self.scan(1)["status"], "unknown")
        self.assertFalse((self.repo / "Cargo.lock").exists())

    def test_no_rust(self):
        self.assertEqual(self.scan(1)["status"], "skipped")
