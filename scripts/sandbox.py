#!/usr/bin/env python3
"""Runs the installer against a throwaway home, a fake game and a local mock autopatch server."""
import argparse
import hashlib
import http.server
import json
import os
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BOX = ROOT / "target" / "sandbox"
VERSIONS = ["0.2.0", "0.1.0"]
# Big enough that progress is visible at the throttled rate.
SIZES = {"bin": 3 << 20, "client": 1 << 20, "compass": 2 << 20, "resources": 8 << 20, "gm": 1 << 20}


def platform():
    arch = "linux-arm64" if os.uname().machine in ("aarch64", "arm64") else "linux-x86"
    return arch, "linux-x86"


def build_server(srv: Path):
    bin_p, compass_p = platform()
    streams = {
        "bin": (f"bin/{bin_p}", f"manifest/bin/{bin_p}"),
        "client": ("client", "manifest/client"),
        "compass": (f"compass/{compass_p}", f"manifest/compass/{compass_p}"),
        "resources": ("resources", "manifest/resources"),
        "gm": ("gm", "manifest/gm"),
    }
    for name, (dl, manifest) in streams.items():
        releases = []
        for v in VERSIONS:
            data = (f"open shen sandbox {name} {v}\n".encode()) * (SIZES[name] // 32)
            if name == "resources":
                data = b"PK\x05\x06" + b"\0" * 18 + data
            (srv / dl).mkdir(parents=True, exist_ok=True)
            (srv / dl / v).write_bytes(data)
            releases.append({"version": v, "sha256": hashlib.sha256(data).hexdigest(), "size": len(data),
                             "released": "2026-12-01T00:00:00Z"})
        shutil.copy(srv / dl / VERSIONS[0], srv / dl / "latest")
        (srv / manifest).parent.mkdir(parents=True, exist_ok=True)
        (srv / manifest).write_text(json.dumps({"schema": 1, "latest": VERSIONS[0], "versions": releases}))


def build_game(box: Path) -> Path:
    pfx = box / "pfx"
    game = pfx / "drive_c" / "Games" / "Genshin Impact"
    plugins = game / "GenshinImpact_Data" / "Plugins"
    plugins.mkdir(parents=True, exist_ok=True)
    (game / "GenshinImpact.exe").write_bytes(b"")
    if not (plugins / "Astrolabe.dll").exists() and not (game / "AstrolabeOrig.dll").exists():
        (plugins / "Astrolabe.dll").write_bytes(b"ORIGINAL ASTROLABE")
    (pfx / "system.reg").write_text("WINE REGISTRY Version 2\n")
    if not (pfx / "user.reg").exists():
        (pfx / "user.reg").write_text("WINE REGISTRY Version 2\n;; All keys relative to \\\\User\\\\S-1-5-21\n\n")
    return game


def serve(srv: Path, rate: int, ready: threading.Event, port_out: list):
    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a, **k):
            super().__init__(*a, directory=str(srv), **k)

        def translate_path(self, path):
            # The client edition rides in the query; the sandbox serves one file for both.
            return super().translate_path(path.split("?", 1)[0])

        def log_message(self, fmt, *args):
            print(f"  mock: {self.command} {self.path} -> {args[1] if len(args) > 1 else ''}", flush=True)

        def copyfile(self, src, dst):
            while chunk := src.read(64 * 1024):
                dst.write(chunk)
                if rate:
                    time.sleep(len(chunk) / rate)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port_out.append(server.server_address[1])
    ready.set()
    server.serve_forever()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--reset", action="store_true", help="wipe the sandbox first (fresh machine)")
    ap.add_argument("--found", action="store_true", help="register the game with a fake An Anime Game Launcher, so detection finds it: the one-click path")
    ap.add_argument("--fail", action="store_true", help="point at a dead server to see the failure screen")
    ap.add_argument("--rate", type=float, default=3.0, help="download speed in MB/s, 0 for unthrottled")
    ap.add_argument("--uninstall", action="store_true", help="open the uninstall flow, as the Apps list would")
    ap.add_argument("--bin", type=Path, default=ROOT / "target" / "debug" / "open-shen-installer")
    args, extra = ap.parse_known_args()

    if args.reset and BOX.exists():
        shutil.rmtree(BOX)
    home = BOX / "home"
    for d in (home / ".local" / "share", home / ".config", home / ".cache", BOX / "tmp"):
        d.mkdir(parents=True, exist_ok=True)
    srv = BOX / "srv"
    if not srv.exists():
        build_server(srv)
    game = build_game(BOX)
    if not args.bin.exists():
        sys.exit(f"{args.bin} is missing; build it first (cargo build)")

    ready, port = threading.Event(), []
    threading.Thread(target=serve, args=(srv, int(args.rate * (1 << 20)), ready, port), daemon=True).start()
    ready.wait()
    url = "http://127.0.0.1:1" if args.fail else f"http://127.0.0.1:{port[0]}"
    config = BOX / "sandbox.toml"
    config.write_text(f'autopatch_url = "{url}"\n')
    aagl = home / ".local" / "share" / "anime-game-launcher" / "config.json"
    if args.found:
        aagl.parent.mkdir(parents=True, exist_ok=True)
        aagl.write_text(json.dumps({"game": {"path": {"global": str(game)}, "wine": {"prefix": str(BOX / "pfx")}}}))
    elif aagl.exists():
        aagl.unlink()

    # A real launcher folder from the parent shell would point detection at the real game.
    parent = {k: v for k, v in os.environ.items() if k != "LAUNCHER_FOLDER"}
    env = dict(parent, HOME=str(home), XDG_DATA_HOME=str(home / ".local" / "share"),
               XDG_CONFIG_HOME=str(home / ".config"), XDG_CACHE_HOME=str(home / ".cache"), TMPDIR=str(BOX / "tmp"),
               OPEN_SHEN_SANDBOX=str(BOX))
    cmd = [str(args.bin)] + (["uninstall", "--gui"] if args.uninstall else [f"--config={config}"]) + extra
    print(f"sandbox: {BOX}\nmock server: {url}\ngame: {game / 'GenshinImpact.exe'} (pick this in Select game)\nrunning: {' '.join(cmd)}\n", flush=True)
    rc = subprocess.call(cmd, env=env)
    print(f"\ninstaller exited {rc}. Re-run to see Update / Repair; --uninstall for the uninstall flow; --reset to start over.")
    sys.exit(rc)


if __name__ == "__main__":
    main()
