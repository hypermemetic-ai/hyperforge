"""Stage the five private LSHIP-9 source dependencies for this checkout."""

import argparse
import hashlib
import io
import os
from pathlib import Path
import tarfile
import tempfile

# From the verified LSHIP-9 offline/SHA256SUMS. Never trust an index or
# checksum supplied alongside an unverified archive.
PINS = {
    "plexus-gen-0.1.1-lship.2": "34804735934e72c69c7fcf85bf0b0a59e91dbc286ae33f6d2c59775f38c2df5e",
    "plexus-ir-json-0.1.1-lship.2": "a0fb8023d8b4743bfed321a484d83d3f64614c4c3fae8dcef33a2773a09ad20c",
    "plexus-macros-0.12.0-lship.2": "c288f9ac9c12179bda93410f4902393bc4c46ef913df704b7af3a6de7ddc8431",
    "plexus-proto-0.1.1-lship.1": "3aa1134cbf0f4432b09c5a8fe291890cd49be0591e9b94961d780117d0d3cdcd",
    "plexus-rpc-0.12.0-lship.2": "2cc1c0bfdfce9203b2e5376c1d03fb9ea3845fef396adb886558630d435cf21c",
}


def main():
    root = Path(__file__).resolve().parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "registry", nargs="?", type=Path,
        default=os.environ.get("HYPERFORGE_LAYERS_REGISTRY")
        or root.parent / "LSHIP-9-review/offline/registry",
        help="LSHIP-9 offline/registry directory (or set HYPERFORGE_LAYERS_REGISTRY)",
    )
    args = parser.parse_args()
    destination = root / ".layers"
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        for name, expected in PINS.items():
            archive = args.registry / f"{name}.crate"
            if not archive.is_file():
                parser.error(f"Missing {archive}. Pass the LSHIP-9 offline/registry directory.")
            data = archive.read_bytes()
            if hashlib.sha256(data).hexdigest() != expected:
                raise SystemExit(f"Checksum mismatch for {name}")
            with tarfile.open(fileobj=io.BytesIO(data)) as package:
                package.extractall(tmp, filter="data")
        if destination.is_symlink():
            raise SystemExit("Refusing to prepare Layers through a .layers symlink.")
        if destination.exists():
            if contents(destination) != contents(Path(tmp)):
                raise SystemExit("Local .layers differs from LSHIP-9. Move it aside before preparing again.")
        else:
            Path(tmp).rename(destination)
    print(f"Verified {len(PINS)} Layers packages in {destination}")


def contents(directory):
    files = {}
    for path in directory.rglob("*"):
        if path.is_symlink():
            raise SystemExit(f"Unexpected symlink in Layers sources at {path}")
        if path.is_file():
            files[path.relative_to(directory)] = path.read_bytes()
    return files


if __name__ == "__main__":
    main()
