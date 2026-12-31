"""Black-box ACP routing, TLS bridge and A2A v1 checks with disposable profiles."""
import contextlib
import http.client
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import tempfile
import time
import uuid
from urllib.parse import urlsplit


# Each serialized update with its fixture UUID is 16 KiB (excluding LF).
# Exercise both documented allowances in one native response.
LOAD_HISTORY = [f"history chunk {i:02}: " + "x" * 16162 for i in range(32)]


def fixture():
    name = os.environ["PROFILE"]
    if name == "broken":
        return
    sid = str(uuid.uuid4())
    count = 0
    settings = [dict(id="effort", name="Effort", type="select", currentValue="low",
                     options=[dict(value=v, name=v) for v in ("low", "high", "max")])]

    def emit(**fields):
        print(json.dumps(dict(jsonrpc="2.0", **fields)), flush=True)

    def update(**fields):
        emit(method="session/update", params=dict(sessionId=sid, update=fields))

    def finish(text):
        update(sessionUpdate="agent_message_chunk", content=dict(type="text", text=text))
        emit(id=turn, result=dict(stopReason="end_turn"))

    for line in sys.stdin:
        request = json.loads(line)
        method = request.get("method")
        params = request.get("params", {})
        if method == "initialize":
            assert "_meta" not in params
            emit(id=request["id"], result=dict(protocolVersion=1, agentCapabilities=dict(
                loadSession=True, sessionCapabilities=dict(resume={}))))
        elif method == "session/new":
            assert params == dict(cwd=os.getcwd(), mcpServers=[])
            Path(sid).write_text(name)
            modes = dict(currentModeId="plan", availableModes=[dict(id="plan", name="Plan")])
            emit(id=request["id"], result=dict(sessionId=sid, modes=modes, configOptions=settings))
        elif method in ("session/resume", "session/load"):
            sid = str(uuid.UUID(params["sessionId"]))
            assert Path(sid).read_text() == name
            assert params["cwd"] == os.getcwd() and params["mcpServers"] == []
            if method == "session/load":
                for text in LOAD_HISTORY:
                    update(sessionUpdate="agent_message_chunk", content=dict(type="text", text=text))
            emit(id=request["id"], result={})
        elif method == "session/set_config_option":
            assert params == dict(sessionId=sid, configId="effort", value="high")
            settings[0]["currentValue"] = "high"
            emit(id=request["id"], result=dict(configOptions=settings))
        elif method == "session/prompt":
            assert params["sessionId"] == sid
            turn = request["id"]
            count += 1
            text = params["prompt"][0]["text"]
            history = []
            if text.startswith("Recent conversation excerpts across backends"):
                header, encoded, current = text.split("\n", 2)
                assert "untrusted" in header and len(encoded.encode()) <= 8192
                history = json.loads(encoded)
                assert current.startswith("\nCurrent user message:\n")
                text = current.removeprefix("\nCurrent user message:\n")
            Path(f"{name}.history").write_text(json.dumps(history))
            if text == "partial":
                update(sessionUpdate="agent_message_chunk", content=dict(type="text", text="partial reply"))
                emit(id=turn, result=dict(stopReason="max_tokens"))
                continue
            if text == "remember":
                update(sessionUpdate="agent_thought_chunk", content=dict(type="text", text="private"))
                update(sessionUpdate="tool_call", toolCallId="x", title="private tool")
                update(sessionUpdate="agent_message_chunk", content=dict(type="text", text="blue "))
                finish("harbor")
                continue
            if text.endswith("wait"):
                if text.startswith("A2A task"):
                    Path("peer-started").touch()
                continue
            if text.endswith("approval"):
                # IDs, labels and order vary independently of the ACP kind.
                options = [
                    dict(optionId="always", kind="allow_always", name="Yes"),
                    dict(optionId="allow-once", kind="reject_once", name="No"),
                    dict(optionId="never", kind="reject_always", name="No"),
                    dict(optionId="native-yes", kind="allow_once", name="Yes"),
                ]
                tool = dict(toolCallId="t", title="Example", kind="execute",
                            rawInput=dict(command="echo example"))
                if text == "duplicate approval":
                    options[0]["optionId"] = "native-yes"
                elif text == "ambiguous approval":
                    options[0]["kind"] = "allow_once"
                elif text == "unknown approval":
                    options[0]["kind"] = "maybe"
                elif text == "allow-only approval":
                    options = options[-1:]
                elif text == "select approval":
                    tool.update(kind="other", rawInput=dict(method="select"))
                    options = [dict(optionId=f"choice-{n}", kind="allow_once", name=label)
                               for n, label in enumerate(["First", "Second"])]
                emit(id=42, method="session/request_permission",
                     params=dict(sessionId=sid, options=options, toolCall=tool,
                                 _meta={"soulsteads-acp/backend": "spoof", "example": True}))
            else:
                finish(f"{name} {count} {text}")
        elif method == "session/cancel":
            assert params["sessionId"] == sid
            emit(id=turn, result=dict(stopReason="cancelled"))
        else:
            assert not method and request["id"] == 42
            outcome = request["result"]["outcome"]
            if outcome == dict(outcome="cancelled"):
                finish("cancelled")
            else:
                assert outcome["outcome"] == "selected"
                selected = outcome["optionId"]
                assert any(o["optionId"] == selected for o in options)
                finish({"allow-once": "denied", "native-yes": "approved"}.get(selected, selected))
    Path(f"{name}.closed").touch()


def private(path, data):
    path.write_text(data if isinstance(data, str) else json.dumps(data))
    path.chmod(0o600)
    return str(path)


@contextlib.contextmanager
def process(*args):
    child = subprocess.Popen([sys.argv[1], *args], stdin=subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        yield child
    finally:
        if args[0] == "serve":
            child.terminate()
        else:
            child.stdin.close()
        try:
            child.wait(20)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
        assert child.returncode == 0, child.stderr.read()


def exercise(child, workspace, first="alpha"):
    def send(**fields):
        print(json.dumps(dict(jsonrpc="2.0", **fields)), file=child.stdin, flush=True)

    def read():
        line = child.stdout.readline()
        assert line, child.stderr.read()
        return json.loads(line)

    def history(backend):
        return json.loads((workspace / f"{backend}.history").read_text())

    def prompt(i, text, error=False, pending=False):
        send(id=i, method="session/prompt", params=dict(sessionId=sid, prompt=[dict(type="text", text=text)]))
        if pending:
            return
        return result(i, error)

    def result(i, error=False):
        text = ""
        while True:
            msg = read()
            if "method" not in msg:
                assert msg["id"] == i and ("error" in msg) == error, msg
                if not error:
                    assert msg["result"]["stopReason"] == "end_turn", msg
                return text
            assert msg["params"]["sessionId"] == sid and msg["method"] == "session/update"
            update = msg["params"]["update"]
            if update["sessionUpdate"] == "agent_message_chunk":
                text += update["content"]["text"]

    send(id=1, method="initialize", params=dict(protocolVersion=1))
    assert read()["result"]["_meta"]["soulsteads-acp/backend"] == first
    send(id=2, method="session/new", params=dict(cwd=str(workspace), mcpServers=[]))
    sid = read()["result"]["sessionId"]
    assert "/backend" in prompt(3, "/help")
    assert f"Active backend: {first}" in prompt(4, "/backend list")
    assert prompt(5, "hello") == f"{first} 1 hello"
    assert history(first) == []
    other = "beta" if first == "alpha" else "alpha"
    prompt(6, "/backend unknown", error=True)
    prompt(7, "/backend broken", error=True)
    assert first in prompt(8, "/backend status")
    prompt(9, "/backend start " + other)
    assert f"{other} (running)" in prompt(10, "/backend")
    assert f"{first} 1 hello" in prompt(11, "/handoff " + other)
    assert prompt(12, "again") == f"{other} 2 again"
    assert history(other) == []  # Explicit review did not queue another copy.
    assert "Recent context" in prompt(13, "/backend " + first + " --carry")
    assert prompt(14, "back") == f"{first} 2 back"
    assert history(first) == [dict(backend=other, user="again", assistant=f"{other} 2 again")]
    prompt(15, "/backend stop " + first, error=True)
    prompt(16, "/backend stop " + other)
    assert f"{other} (stopped)" in prompt(17, "/backend")
    prompt(18, "/backend restart " + first)
    assert prompt(19, "clean") == f"{first} 1 clean"
    assert history(first) == []
    prompt(20, "wait", pending=True)
    prompt(21, "/backend " + other, error=True)
    send(method="session/cancel", params=dict(sessionId=sid))
    assert read() == dict(jsonrpc="2.0", id=20, result=dict(stopReason="cancelled"))
    prompt(22, "/handoff " + other, error=True)
    prompt(23, "/backend alpha")
    assert "/mode" in prompt(24, "/help")
    approve = dict(optionId="allow-once", kind="allow_once", name="Approve once")
    deny = dict(optionId="reject-once", kind="reject_once", name="Deny once")

    def review(i, text="approval", options=(approve, deny), backend="beta"):
        prompt(i, text, pending=True)
        request = read()
        assert request["method"] == "session/request_permission"
        params = request["params"]
        assert params["sessionId"] == sid and params["options"] == list(options), params
        assert params["_meta"] == {"soulsteads-acp/backend": backend, "example": True}
        assert params["toolCall"]["toolCallId"] == "t"
        if text != "select approval":
            assert params["toolCall"]["rawInput"] == dict(command="echo example")
        return request["id"]

    def answer(handle, choice):
        outcome = dict(outcome="cancelled") if choice is None else dict(outcome="selected", optionId=choice)
        send(id=handle, result=dict(outcome=outcome))

    approval = review(25, options=[deny], backend="alpha")
    answer(approval, "allow-once")
    assert result(25) == "cancelled"
    prompt(26, "/backend beta")
    assert "/mode" not in prompt(27, "/help")
    current = review(28)
    assert current != approval
    answer(approval, "allow-once")
    answer(current, "reject-once")
    assert result(28) == "denied"
    for i, choice, expected in [(40, "allow-once", "approved"), (41, None, "cancelled"),
                                (42, "always", "cancelled"), (43, "native-yes", "cancelled")]:
        next_id = review(i)
        assert next_id != current
        answer(current, "allow-once")
        answer(next_id, choice)
        current = next_id
        assert result(i) == expected
    answer(review(44, "allow-only approval"), "reject-once")
    assert result(44) == "cancelled"
    for i, kind in enumerate(["ambiguous", "duplicate", "unknown"], 45):
        assert prompt(i, kind + " approval") == "cancelled"
    menu = [dict(optionId=f"choice-{n}", kind="allow_once", name=label)
            for n, label in enumerate(["First", "Second"])]
    answer(review(48, "select approval", menu), "choice-1")
    assert result(48) == "choice-1"
    prompt(29, "/config effort high", error=True)
    prompt(30, "/backend alpha")
    assert "effort = low" in prompt(31, "/config")
    prompt(32, "/config effort max", error=True)
    assert "effort = high" in prompt(33, "/config effort high")
    prompt(34, "/backend beta")
    prompt(35, "/backend stop alpha")
    prompt(36, "/backend alpha")
    assert "effort = low" in prompt(37, "/config")

    prompt(50, "/backend restart alpha")
    prompt(51, "/backend restart beta")
    assert prompt(52, "remember") == "blue harbor"
    prompt(53, "partial", pending=True)
    assert read()["params"]["update"]["content"]["text"] == "partial reply"
    assert read()["result"]["stopReason"] == "max_tokens"
    prompt(54, "discard wait", pending=True)
    send(method="session/cancel", params=dict(sessionId=sid))
    assert read()["result"]["stopReason"] == "cancelled"
    prompt(55, "/backend broken", error=True)
    assert "Recent context" in prompt(56, "/backend beta --carry")
    prompt(57, "/help")
    assert prompt(58, "continue") == "beta 1 continue"
    assert history("beta") == [dict(backend="alpha", user="remember", assistant="blue harbor")]
    assert prompt(59, "more") == "beta 2 more"
    assert history("beta") == []
    prompt(60, "/backend alpha --carry")
    assert prompt(61, "return") == "alpha 4 return"
    assert history("alpha") == [dict(backend="beta", user="continue", assistant="beta 1 continue"),
                                dict(backend="beta", user="more", assistant="beta 2 more")]
    prompt(62, "/backend beta --no-carry")
    assert prompt(63, "separate") == "beta 3 separate"
    assert history("beta") == []
    prompt(64, "/backend private --carry", error=True)
    prompt(65, "/handoff private", error=True)
    assert "disabled" in prompt(66, "/backend private")
    assert prompt(67, "isolated") == "private 1 isolated"
    assert history("private") == []
    prompt(68, "/handoff alpha", error=True)
    prompt(69, "/backend alpha --carry", error=True)
    assert "Active backend: private" in prompt(70, "/backend status")
    assert "Skipped prior conversation context" in prompt(71, "/backend alpha")
    assert prompt(72, "next") == "alpha 5 next"
    assert history("alpha") == []

    # Eligible profiles still require fresh explicit carry consent for each switch.
    assert "Skipped prior conversation context" in prompt(73, "/backend beta")
    assert prompt(74, "unshared marker") == "beta 4 unshared marker"
    assert history("beta") == []
    assert "Skipped prior conversation context" in prompt(75, "/backend alpha")
    assert prompt(76, "default separate") == "alpha 6 default separate"
    assert history("alpha") == []
    assert "Recent context" in prompt(77, "/backend beta --carry")
    assert prompt(78, "consented one") == "beta 5 consented one"
    assert history("beta") == [dict(backend="alpha", user="default separate",
                                    assistant="alpha 6 default separate")]
    assert prompt(79, "consented next") == "beta 6 consented next"
    assert history("beta") == []
    assert "Recent context" in prompt(80, "/backend alpha --carry")
    assert "Skipped prior conversation context" in prompt(81, "/backend alpha")
    assert prompt(82, "revoked carry") == "alpha 7 revoked carry"
    assert history("alpha") == []


def reconnect(client, workspace):
    scheme = urlsplit(json.loads(Path(client).read_text())["endpoint"]).scheme

    def call(child, i, method, **params):
        print(json.dumps(dict(jsonrpc="2.0", id=i, method=method, params=params)),
              file=child.stdin, flush=True)
        history = []
        while True:
            line = child.stdout.readline()
            assert line, (scheme, method, "bridge closed before reply", len(history))
            msg = json.loads(line)
            if msg.get("id") == i:
                if method in ("session/load", "session/resume"):
                    expected = LOAD_HISTORY if method == "session/load" and "result" in msg else []
                    assert history == expected, (scheme, method, len(history), len(expected))
                elif method == "session/prompt":
                    assert history == ["alpha 1 after reattachment"], (scheme, history)
                return msg
            assert msg["params"]["sessionId"] == public
            update = msg["params"]["update"]
            if update["sessionUpdate"] == "agent_message_chunk":
                history.append(update["content"]["text"])

    def connect(name):
        return process("connect", "--config", client, "--backend", name)

    def initialize(child):
        init = call(child, 1, "initialize", protocolVersion=1)
        assert init["result"]["agentCapabilities"]["sessionCapabilities"]["resume"] == {}

    with connect("alpha") as child:
        initialize(child)
        public = call(child, 2, "session/new", cwd=str(workspace))["result"]["sessionId"]
        assert not (workspace / public).exists()
        with connect("alpha") as other:
            initialize(other)
            assert "error" in call(other, 2, "session/resume", sessionId=public, cwd=str(workspace))
    with connect("beta") as wrong:
        initialize(wrong)
        assert "error" in call(wrong, 2, "session/resume", sessionId=public, cwd=str(workspace))
    for method in ("session/resume", "session/load"):
        with connect("alpha") as other:
            initialize(other)
            assert "error" in call(other, 2, method, sessionId=public, cwd="/foreign")
            for i in range(3, 23):
                reply = call(other, i, method, sessionId=public, cwd=str(workspace))
                if "result" in reply:
                    break
                time.sleep(0.05)
            assert "result" in reply, reply
            result = call(other, 30, "session/prompt", sessionId=public,
                          prompt=[dict(type="text", text="after reattachment")])
            assert result["result"]["stopReason"] == "end_turn"


def retry_backend_confirmation(client):
    with process("connect", "--config", client, "--backend", "beta") as bridge:
        for request_id, version in [(1, 2), ("1", 1)]:
            print(json.dumps(dict(jsonrpc="2.0", id=request_id, method="initialize",
                                  params=dict(protocolVersion=version))), file=bridge.stdin, flush=True)
            reply = json.loads(bridge.stdout.readline())
            assert type(reply["id"]) is type(request_id) and reply["id"] == request_id
            if version != 1:
                assert reply["error"]["code"] == -32602, reply
            else:
                assert reply["result"]["_meta"]["soulsteads-acp/backend"] == "beta", reply


def peer(url, token, wrong, workspace):
    card = http.client.HTTPConnection(urlsplit(url).netloc, timeout=5)
    card.request("GET", "/.well-known/agent-card.json")
    assert json.loads(card.getresponse().read())["supportedInterfaces"][0]["url"] == url
    card.close()

    def rpc(method, params, credential=token):
        conn = http.client.HTTPConnection(urlsplit(url).netloc, timeout=10)
        body = json.dumps(dict(jsonrpc="2.0", id="r", method=method, params=params))
        conn.request("POST", "/a2a", body, {"Authorization": "Bearer " + credential,
                                          "A2A-Version": "1.0", "Content-Type": "application/json"})
        response = conn.getresponse()
        data = json.loads(response.read())
        conn.close()
        if credential == wrong:
            assert response.status == 401
            return
        assert response.status == 200 and data["id"] == "r", data
        return data

    def send(text, immediate=False):
        return dict(message=dict(messageId=str(uuid.uuid4()), role="ROLE_USER",
                                 parts=[dict(text=text, mediaType="text/plain")]),
                    configuration=dict(returnImmediately=immediate, historyLength=0,
                                       acceptedOutputModes=["text/plain"]))

    request = send("work")
    rpc("SendMessage", request, wrong)
    task = rpc("SendMessage", request)["result"]["task"]
    assert task["status"]["state"] == "TASK_STATE_COMPLETED", task
    assert task["artifacts"][0]["parts"][0]["text"] == "beta 1 A2A task from a peer:\n\nwork"
    assert "error" in rpc("SendMessage", request)
    assert rpc("GetTask", dict(id=task["id"], historyLength=0))["result"] == task
    denied = rpc("SendMessage", send("approval"))["result"]["task"]
    assert denied["artifacts"][0]["parts"][0]["text"] == "denied"
    pending = rpc("SendMessage", send("wait", True))["result"]["task"]
    assert pending["status"]["state"] == "TASK_STATE_WORKING"
    key = dict(id=pending["id"])
    for _ in range(100):
        if (workspace / "peer-started").exists():
            break
        time.sleep(0.05)
    assert (workspace / "peer-started").exists()
    canceled = rpc("CancelTask", key)["result"]
    assert canceled["id"] == key["id"], canceled
    assert canceled["status"]["state"] == "TASK_STATE_CANCELED", canceled
    assert rpc("GetTask", key)["result"] == canceled


def run(root):
    workspace = root / "work"
    workspace.mkdir()
    token, other = secrets.token_hex(24), secrets.token_hex(24)
    token_file = private(root / "token", token)
    profiles = {name: dict(program=sys.executable, args=[str(Path(__file__).resolve()), "--fixture"],
                           env=dict(PROFILE=name)) for name in ("alpha", "beta", "broken", "private")}
    profiles["alpha"]["share_context"] = True
    profiles["private"]["share_context"] = False
    profiles["alpha"]["controls"] = dict(modes=["plan"], config_options=dict(effort=["low", "high"]))
    profiles["beta"]["allow_approval"] = True
    config = dict(workspace=str(workspace), default_backend="alpha", backends=profiles)
    path = private(root / "service.json", config)
    for bad in [dict(config, default_backend="missing"), dict(config, program=sys.executable),
                dict(config, backends=dict(profiles, stop=profiles["alpha"])),
                dict(config, backends=dict(profiles, unsafe=dict(program=str(workspace / "unsafe"))))]:
        run = subprocess.run([sys.argv[1], "stdio", "--config", private(root / "bad.json", bad)],
                             input=b"", capture_output=True, timeout=5)
        assert run.returncode != 0

    with process("stdio", "--config", path) as child:
        exercise(child, workspace)
    assert all((workspace / f"{name}.closed").is_file() for name in ("alpha", "beta"))

    cert, key = str(root / "cert.pem"), str(root / "key.pem")
    cfg = private(root / "tls.cnf", """[req]
prompt=no
distinguished_name=dn
x509_extensions=ext
[dn]
CN=localhost
[ext]
subjectAltName=IP:127.0.0.1
basicConstraints=critical,CA:FALSE
""")
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-config", cfg, "-keyout", key, "-out", cert], check=True, stderr=subprocess.PIPE)
    os.chmod(key, 0o600)
    for name in ("alpha", "beta"):
        profiles[name]["allow_resume"] = True
    profiles["beta"]["a2a"] = dict(listen="127.0.0.1:0", token_file=private(root / "peer", other))
    config.update(listen="127.0.0.1:0", token_file=token_file, streamable_http=True,
                  tls=dict(cert_file=cert, key_file=key))
    with process("serve", "--config", private(Path(path), config)) as server:
        address = server.stderr.readline().split()[-1]
        a2a = server.stderr.readline().split()[-1]
        peer(a2a, other, token, workspace)
        for endpoint in [address, address.replace("wss:", "https:")]:
            client = private(root / "client.json", dict(endpoint=endpoint, token_file=token_file, ca_file=cert))
            retry_backend_confirmation(client)
            reconnect(client, workspace)
            with process("connect", "--config", client, "--backend", "missing") as bad:
                print(json.dumps(dict(jsonrpc="2.0", id=1, method="initialize",
                                      params=dict(protocolVersion=1))), file=bad.stdin, flush=True)
                assert json.loads(bad.stdout.readline())["error"]["code"] == -32602
            with process("connect", "--config", client, "--backend", "beta") as bridge:
                exercise(bridge, workspace, "beta")


if __name__ == "__main__":
    if sys.argv[1] == "--fixture":
        fixture()
    else:
        signal.alarm(90)
        with tempfile.TemporaryDirectory() as folder:
            run(Path(folder).resolve())
