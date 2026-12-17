"""Optional real Harness ACP smoke with a disposable no-credential HTTP peer."""
import argparse
import http.server
import json
import os
import pathlib
import subprocess
import tempfile
import threading

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("ask_binary", type=lambda value: pathlib.Path(value).resolve(strict=True))
parser.add_argument("harness_binary", type=lambda value: pathlib.Path(value).resolve(strict=True))
parser.add_argument("--capture", action="store_true", help="Use the bounded workflow text path")
args = parser.parse_args()

calls = []
class Fixture(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        calls.append((self.path, body))
        data=json.dumps({
            "id":"chatcmpl-local-fixture","object":"chat.completion","created":1,"model":"local-fixture",
            "choices":[{"index":0,"message":{"role":"assistant","content":"Native Harness ACP smoke OK."},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":11,"completion_tokens":6,"total_tokens":17},
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type","application/json")
        self.send_header("Content-Length",str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def log_message(self, *args):
        pass
with tempfile.TemporaryDirectory() as d, http.server.ThreadingHTTPServer(('127.0.0.1',0),Fixture) as endpoint:
    folder=pathlib.Path(d).resolve()
    os.chmod(folder,0o700)
    config=folder/'agent.toml'
    config.write_text(f"""
[agent]
id = "acp-check"
instructions = "Respond in plain text."
[provider]
kind = "openai-compat"
base_url = "http://127.0.0.1:{endpoint.server_port}/v1"
model = "local-fixture"
[grants]
workspace = "{folder}"
tools = []
""")
    server=threading.Thread(target=endpoint.serve_forever,daemon=True)
    server.start()
    try:
        out=subprocess.run([
            str(args.ask_binary), *(['--capture'] if args.capture else []), 'Say hello.',
            str(args.harness_binary),
            '--config', str(config), '--home', str(folder/'state'), 'acp',
        ], cwd=folder, capture_output=True,text=True,timeout=30)
    finally:
        endpoint.shutdown()
    print(out.stdout.rstrip())
    print(out.stderr.rstrip())
    assert out.returncode == 0, out
    assert "Native Harness ACP smoke OK." in out.stdout
    assert "EndTurn" in out.stderr
    assert len(calls) == 1 and calls[0][0] == "/v1/chat/completions"
    assert "Say hello." in json.dumps(calls[0][1]["messages"])
    mode = "bounded capture" if args.capture else "streamed updates"
    print(f"Real ACP session from native Harness via {mode}; one local model fixture call")
