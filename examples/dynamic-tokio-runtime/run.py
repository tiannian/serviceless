#!/usr/bin/env python3
"""Build the checked-in crates against static or shared Tokio."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def main():
    if sys.platform not in ("darwin", "linux"):
        raise SystemExit("This example supports macOS and Linux")
    modes = sys.argv[1:] or ["static", "shared"]
    if any(mode not in ("static", "shared") for mode in modes):
        raise SystemExit("usage: python3 run.py [static|shared ...]")
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1"], cwd=HERE))
    tokio = next(p for p in metadata["packages"] if p["name"] == "tokio")
    for mode in modes:
        work = ROOT / "target" / "dynamic-tokio-runtime" / mode
        work.mkdir(parents=True, exist_ok=True)
        config = []
        if mode == "shared":
            vendor = work / "tokio"
            if vendor.exists():
                shutil.rmtree(vendor)
            shutil.copytree(Path(tokio["manifest_path"]).parent, vendor)
            manifest = vendor / "Cargo.toml"
            content = manifest.read_text()
            content = content.replace('[lib]\n', '[lib]\ncrate-type = ["dylib"]\n', 1)
            if 'crate-type = ["dylib"]' not in content:
                raise RuntimeError("Tokio manifest has no [lib] section")
            manifest.write_text(content)
            config = ["--config", f'patch.crates-io.tokio.path="{vendor}"']
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(work / "target")
        env["RUSTFLAGS"] = "-C prefer-dynamic"
        print(f"\n=== {mode}: Tokio {tokio['version']} ===", flush=True)
        run("cargo", "build", *config, "--workspace", cwd=HERE, env=env)
        debug = work / "target" / "debug"
        extension = "dylib" if sys.platform == "darwin" else "so"
        plugins = [debug / f"libplugin_{name}.{extension}" for name in ("a", "b")]
        # Cargo supplies the matching Rust standard library and dependency search paths.
        run("cargo", "run", *config, "-p", "host", "--", mode, *map(str, plugins), cwd=HERE, env=env)
        for binary in [debug / "runtime-host", *plugins]:
            print(f"\nDynamic dependencies: {binary.name}", flush=True)
            run(*(["otool", "-L"] if sys.platform == "darwin" else ["ldd"]), str(binary))


if __name__ == "__main__":
    main()
