#!/usr/bin/env -S uv run
"""Build the Rust PWA candidate without touching the deployed web/dist."""
import hashlib
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import shutil
import tempfile
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
# Published by the Apteronotus repository's Pages workflow (github.com/0x53A/apteronotus).
APTERONOTUS_PAGES = "https://0x53a.github.io/apteronotus/pkg/"
MAX_DOWNLOAD = 64 * 1024 * 1024


def fetch(url):
    with urllib.request.urlopen(urllib.request.Request(url, headers={"Cache-Control": "no-cache"}), timeout=60) as response:
        data = response.read(MAX_DOWNLOAD + 1)
    if len(data) > MAX_DOWNLOAD:
        raise ValueError(f"{url} exceeds {MAX_DOWNLOAD} bytes")
    return data


def download_apteronotus(base, package):
    """Fetch a published wasm-pack web/pkg into `package`; reject anything unexpected."""
    if not base.startswith("https://"):
        raise ValueError("--apteronotus-url must be an https URL")
    base = base.rstrip("/") + "/"
    script = fetch(base + "apteronotus_app.js")
    wasm = fetch(base + "apteronotus_app_bg.wasm")
    if not wasm.startswith(b"\0asm"):
        raise ValueError("Downloaded Apteronotus wasm has no WebAssembly header")
    text = script.decode("utf-8")
    if "apteronotus_app_bg.wasm" not in text:
        raise ValueError("Downloaded Apteronotus script is not the wasm-pack loader")
    # wasm-bindgen inline JS lives under snippets/ and is imported by relative path.
    snippets = sorted(set(re.findall(r"""from\s+['"]\./(snippets/[A-Za-z0-9_./-]+\.js)['"]""", text)))
    if any(".." in path.split("/") for path in snippets):
        raise ValueError("Unsafe Apteronotus snippet path")
    (package / "apteronotus_app.js").write_bytes(script)
    (package / "apteronotus_app_bg.wasm").write_bytes(wasm)
    for path in snippets:
        (package / path).parent.mkdir(parents=True, exist_ok=True)
        (package / path).write_bytes(fetch(base + path))


def bundle_apteronotus(directory, package):
    """Keep player releases addressable for tabs on older frontend releases."""
    files = [package / "apteronotus_app.js", package / "apteronotus_app_bg.wasm"]
    if not all(path.is_file() for path in files):
        raise ValueError("--apteronotus-pkg must contain a built Apteronotus web/pkg")
    # wasm-bindgen may emit additional modules below snippets/.
    files += sorted(path for path in (package / "snippets").rglob("*") if path.is_file())
    digest = hashlib.sha256()
    for path in files:
        digest.update(path.relative_to(package).as_posix().encode())
        digest.update(path.read_bytes())
    destination = directory / "assets" / ("apteronotus-" + digest.hexdigest()[:20])
    for path in files:
        target = destination / path.relative_to(package)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, target)
    (directory / "apteronotus.json").write_text(json.dumps({
        "module": "./" + (destination / "apteronotus_app.js").relative_to(directory).as_posix()
    }))
    print("Apteronotus bundle:", destination.name)


def seal_release(directory):
    template = (ROOT / "crates/web/service-worker.js").read_text().replace("// SHARE_INBOX", (ROOT / "crates/web/public/share-inbox.js").read_text())
    assets = [
        {"path": "./" + path.relative_to(directory).as_posix(),
         "hash": hashlib.sha256(path.read_bytes()).hexdigest()}
        for path in sorted(directory.rglob("*"))
        if path.is_file() and path.name != "service-worker.js" and path.suffix != ".map"
    ]
    version = hashlib.sha256((json.dumps(assets) + template).encode()).hexdigest()
    (directory / "service-worker.js").write_text(
        "const BUILD = " + json.dumps({"version": version, "assets": assets}) + ";\n" + template
    )
    return version


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--public-url", default="/", help="Absolute site path, e.g. /demodex/")
    parser.add_argument("--standalone", action="store_true", help="Start without assuming a same-origin daemon")
    parser.add_argument("--dist", type=Path, default=ROOT / "web/.rust-dist")
    player = parser.add_mutually_exclusive_group()
    player.add_argument("--apteronotus-pkg", type=Path, help="Bundle a locally built Apteronotus web/pkg player")
    player.add_argument("--apteronotus-url", nargs="?", const=APTERONOTUS_PAGES, metavar="URL",
                        help=f"Download and bundle the published player (default {APTERONOTUS_PAGES})")
    args = parser.parse_args()
    if not args.public_url.startswith("/") or args.public_url.startswith("//") or any(c in args.public_url for c in "?#"):
        parser.error("--public-url must be an absolute site path")
    env = os.environ | {"CARGO_TARGET_DIR": str(ROOT / "target/rust-pwa"),
                        "DEMODEX_STANDALONE": "1" if args.standalone else "0", "NO_COLOR": "true"}
    # NixOS needs the loader wrapper; ordinary Linux runners use rustup directly.
    if env.get("DEMODEX_DYNAMIC_LINKER"):
        env["RUSTC"] = str(ROOT / "tools/rustc-nightly.sh")
    subprocess.run(["trunk", "build", "--release", "--locked", "--config", "crates/web/Trunk.toml",
                    "--public-url", args.public_url.rstrip("/") + "/", "--dist", str(args.dist.resolve())],
                   cwd=ROOT, env=env, check=True)
    if args.apteronotus_pkg:
        bundle_apteronotus(args.dist.resolve(), args.apteronotus_pkg.resolve())
    elif args.apteronotus_url:
        with tempfile.TemporaryDirectory(prefix="apteronotus-pkg-") as package:
            download_apteronotus(args.apteronotus_url, Path(package))
            bundle_apteronotus(args.dist.resolve(), Path(package))
    print("PWA release:", seal_release(args.dist.resolve()))
