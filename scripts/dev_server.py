"""Serve the ThreeX browser example and reload it after source edits."""
import argparse
import itertools
import json
import mimetypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from threading import Condition, Event, Thread
import time
from urllib.parse import quote, unquote, urlsplit
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[1]
EXAMPLES = ROOT / "apps/examples"
PACKAGE = ROOT / "packages/threex"
CRATES = [ROOT / "crates" / name for name in ("core", "renderer", "wasm")]
BUNDLE = "/packages/threex/wasm/"
CLIENT = """<script>
const changes = new EventSource('/__threex/events');
changes.onmessage = event => {
  if (event.data !== 'GENERATION') { changes.close(); location.reload(); }
};
</script>"""


def snapshot(paths):
    result = {}
    for path in paths:
        try:
            result[path] = path.stat().st_mtime_ns
        except FileNotFoundError:
            pass  # Editors can replace a file between enumeration and stat.
    return result


def rust_sources():
    yield ROOT / "Cargo.toml"
    yield ROOT / "Cargo.lock"
    for crate in CRATES:
        yield crate / "Cargo.toml"
        yield crate / "build.rs"
        yield from (crate / "src").rglob("*.rs")
        yield from (crate / "src").rglob("*.wgsl")


def web_sources():
    yield from (p for p in EXAMPLES.rglob("*") if p.is_file())
    yield from PACKAGE.glob("*.js")


def build_wasm(output):
    if shutil.which("wasm-pack"):
        subprocess.run(["wasm-pack", "build", "crates/wasm", "--dev", "--target", "web",
                        "--out-dir", str(output)], cwd=ROOT, check=True)
        return
    if not shutil.which("wasm-bindgen"):
        raise RuntimeError("Install wasm-pack or the wasm-bindgen CLI matching Cargo.lock.")
    result = subprocess.run(["cargo", "build", "--target", "wasm32-unknown-unknown",
                             "-p", "threex-wasm", "--message-format=json-render-diagnostics"],
                            cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True)
    for message in map(json.loads, result.stdout.splitlines()):
        if message.get("reason") == "compiler-artifact" and message["target"]["name"] == "threex_wasm":
            for path in message["filenames"]:
                if path.endswith(".wasm"):
                    subprocess.run(["wasm-bindgen", "--target", "web", "--out-dir", str(output),
                                    path], cwd=ROOT, check=True)
                    return
    raise RuntimeError("Cargo did not produce threex_wasm.wasm")


class Preview:
    def __init__(self, directory):
        self.directory = directory.resolve()
        self.condition = Condition()
        self.session = uuid4().hex
        self.version = 0
        self.bundle = "initial"
        self.building = True

    def token(self):
        return f"{self.session}-{self.version}"

    def publish(self, bundle=None):
        with self.condition:
            if bundle is not None:
                self.bundle = bundle
                self.building = False
            self.version += 1
            self.condition.notify_all()

    def module_bundle(self):
        with self.condition:
            if self.bundle == "initial" and not all(
                (PACKAGE / "wasm" / name).is_file()
                for name in ("threex_wasm.js", "threex_wasm_bg.wasm")
            ):
                self.condition.wait_for(lambda: self.bundle != "initial" or not self.building)
                if self.bundle == "initial":
                    return None
            return self.bundle

    def watch_web(self, stop):
        web = snapshot(web_sources())
        while not stop.wait(0.4):
            current = snapshot(web_sources())
            if current != web:
                web = current
                self.publish()

    def watch_rust(self):
        rust = None
        attempts = itertools.count()
        while True:
            current = snapshot(rust_sources())
            if current != rust:
                rust = current
                with self.condition:
                    self.building = True
                name = f"build-{next(attempts)}"
                output = self.directory / name
                try:
                    build_wasm(output)
                    for file in ("threex_wasm.js", "threex_wasm_bg.wasm"):
                        if not (output / file).is_file():
                            raise RuntimeError(f"Missing {file}")
                    # A save during compilation supersedes this build.
                    if snapshot(rust_sources()) == current:
                        self.publish(name)
                        print("WASM ready", flush=True)
                except (OSError, RuntimeError, subprocess.CalledProcessError) as error:
                    print(f"WASM build failed: {error}", file=sys.stderr, flush=True)
                    with self.condition:
                        self.building = False
                        self.condition.notify_all()
                if self.bundle != name and output.exists():
                    shutil.rmtree(output)
                # Keep one prior successful bundle for module requests already in flight.
                builds = sorted(self.directory.glob("build-*"), key=lambda p: int(p.name[6:]))
                for obsolete in builds[:-2]:
                    shutil.rmtree(obsolete)
            time.sleep(0.4)


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        url = unquote(urlsplit(self.path).path)
        preview = self.server.preview
        if url == "/__threex/events":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                while True:
                    with preview.condition:
                        token = preview.token()
                    self.wfile.write(f"data: {token}\n\n".encode())
                    self.wfile.flush()
                    with preview.condition:
                        preview.condition.wait_for(lambda: preview.token() != token, timeout=15)
            except (BrokenPipeError, ConnectionResetError):
                pass
            return
        if url in ("/", "/apps/examples"):
            return self.redirect("/apps/examples/")
        if url.startswith(BUNDLE):
            bundle = preview.module_bundle()
            if bundle is None:
                return self.send_error(503, "WASM build failed; see the development terminal")
            return self.redirect(f"/__threex/{bundle}/" + url[len(BUNDLE):])
        if url.startswith("/__threex/"):
            version, _, relative = url[len("/__threex/"):].partition("/")
            if version == "initial":
                root = PACKAGE / "wasm"
            elif version.startswith("build-") and version[6:].isascii() and version[6:].isdigit():
                root = preview.directory / version
            else:
                return self.send_error(404)
        elif url.startswith("/apps/examples/"):
            root, relative = EXAMPLES, url[len("/apps/examples/"):] or "index.html"
        elif url.startswith("/packages/threex/"):
            root, relative = PACKAGE, url[len("/packages/threex/"):]
        else:
            return self.send_error(404)

        try:
            file = (root / relative).resolve()
            if not file.is_relative_to(root) or not file.is_file():
                return self.send_error(404)
            # Capture generation before reading so a concurrent edit always triggers another load.
            token = preview.token()
            data = file.read_bytes()
        except (ValueError, RuntimeError, OSError):
            return self.send_error(404)
        if file.suffix == ".html":
            data += CLIENT.replace("GENERATION", token).encode()
        self.send_response(200)
        self.send_header("Content-Type", mimetypes.guess_type(file.name)[0] or "application/octet-stream")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        try:
            self.wfile.write(data)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def redirect(self, path):
        self.send_response(302)
        self.send_header("Location", quote(path, safe="/"))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port", nargs="?", default=8080, type=int)
    parser.add_argument("--bind", default="127.0.0.1")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="threex-preview-") as temp:
        preview = Preview(Path(temp))
        with ThreadingHTTPServer((args.bind, args.port), Handler) as server:
            server.preview = preview
            Thread(target=server.serve_forever, daemon=True).start()
            stop = Event()
            watcher = Thread(target=preview.watch_web, args=(stop,), daemon=True)
            watcher.start()
            print(f"http://{args.bind}:{server.server_port}/apps/examples/", flush=True)
            try:
                preview.watch_rust()
            except KeyboardInterrupt:
                pass
            finally:
                stop.set()
                watcher.join()
                server.shutdown()


if __name__ == "__main__":
    main()
