#!/usr/bin/env python3
"""Build an isolated signed Windows installation with a harmless synthetic title.

The same installation as tools/play-fixture.sh, built on Windows itself: a plain
`cargo build` for the host target in place of `cargo xwin`, OpenSSL from Git for
Windows (or PATH) for the disposable Ed25519 key and the signature, and Python's
standard library in place of jq and sha256sum.

Run from anywhere: python tools/play-fixture.py [--target-dir DIR]
The last line printed is the installation directory, for LARP_SIGNED_ROOT.
The launcher it builds trusts only the disposable key: never distribute it.
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

LAUNCHER = Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-msvc"


def openssl() -> str:
    found = shutil.which("openssl")
    if found:
        return found
    # Git for Windows ships OpenSSL beside git: <Git>\cmd\git.exe, <Git>\mingw64\bin\openssl.exe.
    git = shutil.which("git")
    if git:
        candidate = Path(git).resolve().parent.parent / "mingw64" / "bin" / "openssl.exe"
        if candidate.is_file():
            return str(candidate)
    sys.exit("play-fixture: no openssl on PATH or beside git")


def run(args: list, **kwargs) -> subprocess.CompletedProcess:
    return subprocess.run(args, check=True, **kwargs)


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--target-dir",
        type=Path,
        default=Path(tempfile.gettempdir()) / "larp-play-fixture-target",
        help="Cargo target directory for the pinned build (default: a folder in the temp directory, "
        "so the normal launcher build keeps no test key; CARGO_TARGET_DIR is not used)",
    )
    target_dir = parser.parse_args().target_dir.resolve()
    if target_dir == (LAUNCHER / "target").resolve():
        sys.exit("play-fixture: use a target directory of its own, not the launcher's own target")
    ssl = openssl()

    dest = Path(tempfile.mkdtemp(prefix="larp-play-fixture-"))
    (dest / "bin").mkdir()
    with tempfile.TemporaryDirectory(prefix="larp-play-fixture-key-") as keys:
        key = Path(keys) / "key.pem"
        run([ssl, "genpkey", "-algorithm", "Ed25519", "-out", str(key)])
        public = run([ssl, "pkey", "-in", str(key), "-pubout", "-outform", "DER"], capture_output=True).stdout
        if len(public) < 32:
            sys.exit("play-fixture: openssl gave no Ed25519 public key")
        pin = public[-32:].hex()

        env = dict(os.environ, LARP_RELEASE_KEY_HEX=pin, CARGO_TARGET_DIR=str(target_dir))
        run(
            ["cargo", "build", "--release", "--locked", "--target", TARGET, "-p", "larp-launcher",
             "--bin", "larp-launcher", "--example", "exit_fixture"],
            cwd=LAUNCHER,
            env=env,
        )
        release = target_dir / TARGET / "release"
        shutil.copyfile(release / "larp-launcher.exe", dest / "larp-launcher.exe")
        (dest / "options.ini").write_text("launcher_setup=done\n", encoding="utf-8", newline="\n")
        # The manifest names release v0.6, so the launcher does not import options.ini and
        # reads only lmb.toml: without setup_done there it opens on Setup, not Home.
        (dest / "lmb.toml").write_text("[meta]\nsetup_done = true\n", encoding="utf-8", newline="\n")
        shutil.copyfile(release / "examples" / "exit_fixture.exe", dest / "bin" / "larp.exe")
        (dest / "title.exe").touch()
        (dest / "MicrosoftGame.config").write_text(
            "<Game><TitleId>1234ABCD</TitleId></Game>\n", encoding="utf-8", newline="\n"
        )
        for name in ("settings-schema.json", "conflicts.json"):
            shutil.copyfile(LAUNCHER / "compat" / "v0.6" / name, dest / "bin" / name)
        (dest / "env.ini").write_text(
            "LARP_FRAME_RATE=144\nLARP_TEST_KEEP=x=y\nLARP_TEST_REMOVE=\n", encoding="utf-8", newline="\n"
        )

        schema = json.loads((dest / "bin" / "settings-schema.json").read_text(encoding="utf-8"))
        engine = sha256(dest / "bin" / "larp.exe")
        manifest = {
            "format": "larp.launcher", "major": 1, "minor": 4,
            "release": schema["release"], "commit": schema["commit"], "min_launcher": "0.1.0",
            "required": ["run-v1"], "features": ["run-v1"],
            "binaries": {"x86-64-v3": {"path": "bin/larp.exe", "sha256": engine}},
            "select": "cpu-variant",
            "files": {
                "bin/larp.exe": engine,
                "bin/settings-schema.json": sha256(dest / "bin" / "settings-schema.json"),
                "bin/conflicts.json": sha256(dest / "bin" / "conflicts.json"),
            },
            "requires": {"always": [], "streamline": [], "skodar": []},
            "paths": {
                "title_hint": "game-dir.txt", "options": "options.ini",
                "game_settings": "data/1234ABCD/settings.ini", "bindings": "bindings.ini",
                "controls": "controls.ini", "env": "env.ini", "ui": "launcher.ini", "data": "data",
                "saves": "saves", "logs": "logs", "cache_default": "cache",
            },
            "launch": {"protocol": "run-v1", "cwd": "root", "console": "series-x", "mutex": "one", "channel": 0},
            "catalog": {"schema": "bin/settings-schema.json", "conflicts": "bin/conflicts.json",
                        "presets": [], "query": False},
            "cache": {"shader_hash": engine, "pack": engine, "tune": engine, "abi": "v1", "segments": {}},
            "updates": {"channel": "off"},
            "issues": "https://github.com/larp-more-better/larp-more-better/issues/new",
            "extensions": {"future": []},
        }
        manifest_path = dest / "launcher-manifest.json"
        manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n")
        run([ssl, "pkeyutl", "-sign", "-rawin", "-inkey", str(key), "-in", str(manifest_path),
             "-out", str(dest / "launcher-manifest.json.sig")])
    print(dest)


if __name__ == "__main__":
    main()
