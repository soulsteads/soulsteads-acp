#!/usr/bin/env python3
"""Drive an unpacked ACP CLI as a real stdio caller through loopback."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import secrets
import selectors
import signal
import subprocess
import sys
import tempfile

TEXT = "ACP native package fixture reply"
SESSION = "release-fixture-session"


def write(stream, value):
    stream.write(json.dumps(value, separators=(",", ":")) + "\n")
    stream.flush()


def synthetic_agent():
    for line in sys.stdin:
        request = json.loads(line)
        method = request["method"]
        if method == "initialize":
            assert request["params"]["clientCapabilities"]["terminal"] is False
            result = {"protocolVersion": 1, "agentCapabilities": {}}
        elif method == "session/new":
            assert request["params"]["cwd"] == os.getcwd() and request["params"]["mcpServers"] == []
            result = {"sessionId": SESSION}
        elif method == "session/prompt":
            params = request["params"]
            assert params["sessionId"] == SESSION
            assert params["prompt"] == [{"type": "text", "text": "Release fixture prompt"}]
            write(sys.stdout, {"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": SESSION,
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": TEXT}},
            }})
            result = {"stopReason": "end_turn"}
        else:
            raise AssertionError(f"Unexpected fixture method {method}")
        write(sys.stdout, {"jsonrpc": "2.0", "id": request["id"], "result": result})


def read_line(stream):
    # Use single-byte reads to avoid hiding a buffered second line from select.
    with selectors.DefaultSelector() as selector:
        selector.register(stream, selectors.EVENT_READ)
        content = bytearray()
        while len(content) < 8192:
            if not selector.select(8):
                raise AssertionError("Timed out waiting for an ACP reply")
            chunk = os.read(stream.fileno(), 1)
            if chunk == b"\n":
                return content.decode()
            if not chunk:
                raise AssertionError("ACP subprocess closed before its reply")
            content.extend(chunk)
        raise AssertionError("Fixture reply exceeded its size limit")


def private_file(path, data):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as stream:
        stream.write(data)


def shutdown(proc):
    if proc.poll() is None:
        proc.send_signal(signal.SIGTERM)
    try:
        proc.wait(timeout=9)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=4)
        raise AssertionError("ACP subprocess did not stop")


def event(bridge, request_id, method, params, notices=None):
    write(bridge.stdin, {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
    for _ in range(8):
        value = json.loads(read_line(bridge.stdout))
        if value.get("id") == request_id:
            return value["result"]
        assert notices is not None and value["method"] == "session/update"
        notices.append(value["params"]["update"]["content"]["text"])
    raise AssertionError("Missing ACP method result")


def smoke(binary):
    with tempfile.TemporaryDirectory(prefix="acp-packaged.") as temporary, ExitStack() as cleanup:
        root = Path(temporary).resolve()
        workspace = root / "workspace"
        workspace.mkdir(mode=0o700)
        token = root / "token"
        private_file(token, secrets.token_hex(32))
        server_config = root / "server.json"
        private_file(server_config, json.dumps({
            "listen": "127.0.0.1:0", "token_file": str(token), "workspace": str(workspace),
            "program": sys.executable, "args": [str(Path(__file__).resolve()), "--agent"],
        }))
        server = subprocess.Popen([binary, "serve", "--config", server_config],
                                  stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                  stderr=subprocess.PIPE, env={})
        cleanup.callback(shutdown, server)
        ready = read_line(server.stderr)
        prefix = "soulsteads-acp: listening on ws://127.0.0.1:"
        assert ready.startswith(prefix) and ready.endswith("/acp"), ready
        endpoint = ready.removeprefix("soulsteads-acp: listening on ")
        client_config = root / "client.json"
        private_file(client_config, json.dumps({"endpoint": endpoint, "token_file": str(token)}))
        bridge = subprocess.Popen([binary, "connect", "--config", client_config],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, text=True, env={})
        cleanup.callback(shutdown, bridge)
        assert event(bridge, 1, "initialize", {"protocolVersion": 1})["protocolVersion"] == 1
        session = event(bridge, 2, "session/new", {"cwd": str(workspace), "mcpServers": []})
        assert session["sessionId"] == SESSION
        messages = []
        assert event(bridge, 3, "session/prompt", {
            "sessionId": SESSION, "prompt": [{"type": "text", "text": "Release fixture prompt"}],
        }, notices=messages)["stopReason"] == "end_turn"
        assert messages == [TEXT]
        bridge.stdin.close()
        assert bridge.wait(timeout=9) == 0
        shutdown(server)
        assert server.returncode == 0
        assert token.read_text().encode() not in server.stderr.read()
    print("Installed ACP: authenticated loopback WebSocket, real stdio roundtrip, session update and clean shutdown.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agent", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("binary", type=Path, nargs="?")
    args = parser.parse_args()
    if args.agent:
        synthetic_agent()
    elif args.binary:
        smoke(args.binary.resolve(strict=True))
    else:
        parser.error("binary required")
