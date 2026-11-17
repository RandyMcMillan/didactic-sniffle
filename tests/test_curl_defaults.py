import http.server
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import unittest


ROOT = Path(__file__).resolve().parents[1]


def rust_function(source, name):
    start = source.index(f"fn {name}(")
    opening = source.index("{", start)
    depth = 1
    end = opening + 1
    while depth:
        depth += (source[end] == "{") - (source[end] == "}")
        end += 1
    return source[start:end]


def rust_functions(source, names):
    return "\n\n".join(rust_function(source, n) for n in names)


class API(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        injected = self.headers.get("X-Pool-Curlrc") == "injected"
        self.server.requests.append((self.path, body, injected))
        self.send_response(403 if injected else 200)
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"{}")

    def log_message(self, *_):
        pass


class CurlDefaultsTest(unittest.TestCase):
    def test_local_api_post_ignores_curlrc(self):
        # The curlrc-injection contract lives in kubo_api::post now; the
        # original main.rs it was extracted from is long restructured away.
        kubo_api = (ROOT / "src/kubo_api.rs").read_text()
        util = (ROOT / "src/util.rs").read_text()
        # Strip log macros: the extracted probe compiles without the
        # `log` crate; the behavior under test is the curl argv.
        post_fn = rust_function(kubo_api, "post").replace("log::trace!(...);", "")
        post_fn = "\n".join(
            l for l in post_fn.splitlines() if "log::" not in l
        )

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), API)
        server.requests = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix="pool-curl-regression-") as tmp:
                tmp = Path(tmp)
                (tmp / ".curlrc").write_text('header = "X-Pool-Curlrc: injected"\n')
                env = dict(
                    os.environ,
                    CURL_HOME=str(tmp),
                    HOME=str(tmp),
                    XDG_CONFIG_HOME=str(tmp),
                    NO_PROXY="127.0.0.1",
                    no_proxy="127.0.0.1",
                )
                url = f"http://127.0.0.1:{server.server_port}/api/v0/id"
                control = subprocess.run(
                    ["curl", "-sf", "-X", "POST", url],
                    env=env, capture_output=True, timeout=10,
                )
                self.assertEqual(control.returncode, 22, "must reproduce HTTP 403")
                print("\n========== REPRODUCED: curl defaults cause HTTP 403 ==========")
                # Compile the actual helpers without Cargo or the Kubo FFI build.
                helpers = rust_functions(util, ("run",)) + "\n\n" + post_fn
                rust = (
                    "use std::process::Command;\n" + helpers +
                    "\nfn main() {\n"
                    "let port: u16 = std::env::args().nth(1).unwrap().parse().unwrap();\n"
                    'assert_eq!(post(port, "/id").as_deref(), Some("{}"));\n'
                    "}\n"
                )
                (tmp / "probe.rs").write_text(rust)
                subprocess.run(
                    ["rustc", "--edition=2021", str(tmp / "probe.rs"),
                     "-o", str(tmp / "probe")],
                    check=True, timeout=60,
                )
                subprocess.run(
                    [str(tmp / "probe"), str(server.server_port)],
                    env=env, check=True, timeout=10,
                )
                self.assertEqual(len(server.requests), 2)
                self.assertEqual(server.requests[1], ("/api/v0/id", b"", False))
                print("========== PASSED: kubo_api::post ignores curl defaults ==========")
        finally:
            server.shutdown()
            server.server_close()
            thread.join()


if __name__ == "__main__":
    unittest.main(verbosity=2)
