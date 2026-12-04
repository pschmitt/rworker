"""Exercise the shared inventory refresher and its HTTP read API with fake providers."""
from concurrent.futures import ThreadPoolExecutor
import base64
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def verify_log_stream(address, origin, job, expected_opcode, expected):
    nonce = base64.b64encode(os.urandom(16)).decode()
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(5)
        connection.connect(str(address))
        connection.sendall((
            f"GET /v1/ui/follow/raw-logs/example-worker/{job} HTTP/1.1\r\n"
            "Host: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n"
            f"Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {nonce}\r\n"
            f"Origin: {origin}\r\nRemote-User: operator\r\n\r\n"
        ).encode())
        with connection.makefile("rb") as response:
            assert response.readline().startswith(b"HTTP/1.1 101")
            while (line := response.readline()) != b"\r\n":
                assert line
            received = b""
            while len(received) < len(expected):
                opcode, size = response.read(2)
                assert size < 126
                payload = response.read(size)
                # Quiet streams send a heartbeat text frame; it is not log data.
                if opcode == expected_opcode and payload != b'{"heartbeat":true}':
                    received += payload
            if expected_opcode == 0x81:
                assert expected.decode() in json.loads(received)["snapshot"]
            else:
                assert received == expected


def masked_text(text):
    """A client text frame (clients must mask)."""
    payload = text.encode()
    assert len(payload) < 126
    mask = os.urandom(4)
    return bytes([0x81, 0x80 | len(payload)]) + mask + bytes(
        byte ^ mask[index % 4] for index, byte in enumerate(payload))


def open_updates(connection, origin, *headers):
    nonce = base64.b64encode(os.urandom(16)).decode()
    connection.sendall((
        "GET /v1/ui/updates HTTP/1.1\r\n"
        "Host: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n"
        f"Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {nonce}\r\nOrigin: {origin}\r\n"
        + "".join(f"{header}\r\n" for header in headers) + "\r\n"
    ).encode())
    response = connection.makefile("rb")
    assert response.readline().startswith(b"HTTP/1.1 101")
    while (line := response.readline()) != b"\r\n":
        assert line
    return response


def verify_updates_stream(address, origin, token):
    """The console's one event channel: typed JSON messages, first-message auth."""
    def connect():
        connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        connection.settimeout(5)
        connection.connect(str(address))
        return connection

    # A proxy-authenticated console gets typed messages: the heartbeat at
    # once, and the inventory because the first snapshot is news.
    with connect() as connection:
        response = open_updates(connection, origin, "Remote-User: operator")
        connection.sendall(masked_text(token))
        seen = set()
        while not {"heartbeat", "inventory"} <= seen:
            opcode, size = response.read(2)
            assert opcode == 0x81 and size < 126
            seen.add(json.loads(response.read(size))["type"])
    # Without a proxy the first message must be the token.
    with connect() as connection:
        response = open_updates(connection, origin)
        connection.sendall(masked_text(token))
        opcode, size = response.read(2)
        assert opcode == 0x81 and json.loads(response.read(size))["type"] in {"heartbeat", "inventory"}
    with connect() as connection:
        response = open_updates(connection, origin)
        connection.sendall(masked_text("wrong" * 8))
        opcode, size = response.read(2)
        assert opcode == 0x88, opcode
        assert int.from_bytes(response.read(size)[:2], "big") == 4401


def verify_inventory_stream(binary, address, env, workers):
    env = dict(env, PATH=os.environ["PATH"], RWORKER_INVENTORY_HTTP_SOCKET=str(address))
    try:
        response = subprocess.run([str(binary), "__inventory-websocket"], env=env,
                                  capture_output=True, timeout=2)
        output = response.stdout
    except subprocess.TimeoutExpired as error:
        output = error.stdout or b""
    frames = [json.loads(line) for line in output.splitlines() if line]
    assert frames == [workers], frames
    env.update(RWORKER_CONTROL_SOCKET=str(address.parent / "absent-control.sock"), TERM="xterm")
    try:
        subprocess.run([str(binary), "ls", "-w"], stdin=subprocess.DEVNULL, env=env,
                       capture_output=True, timeout=1.5, check=True)
        raise AssertionError("watch exited before the timeout")
    except subprocess.TimeoutExpired as error:
        assert b"Live: rworker ls" in (error.stdout or b"")


def verify(binary, root, web_enabled):
    credentials = root / "credentials.json"
    credentials.write_text(json.dumps({"fake": {"data": dict.fromkeys(
        ["auth_url", "region", "application_credential_id", "application_credential_secret"], "fake"
    )}}))
    token = root / "token"
    token.write_text("fake")
    settings = root / "settings.json"
    settings.write_text(json.dumps({
        "adhocPrefix": "example-", "poolPrefix": "pool-", "openstackSecretName": "fake",
        "openstackSecretFile": str(credentials), "netbirdTokenFile": str(token),
        "netbirdApi": "https://example.invalid",
    }))
    calls = root / "calls"
    pause = root / "pause"
    fixture = json.dumps([{"Name": "example-worker", "Status": "ACTIVE", "Properties": {}}])
    for name, program in {
        "curl": "print('[]')",
        "ssh": "import sys, time\nif 'archive-only' in sys.argv[-1]: sys.exit(126)\n"
               "print('fixture log first', flush=True)\n"
               "time.sleep(0.1)\nprint('fixture log second', flush=True)",
        "openstack": f"with open({str(calls)!r}, 'a') as log:\n"
                     f"    print('read', file=log)\n"
                     f"from pathlib import Path\nimport time\n"
                     f"if Path({str(pause)!r}).exists():\n    time.sleep(0.5)\n"
                     f"print({fixture!r})",
    }.items():
        path = root / name
        path.write_text(f"#!{sys.executable}\n{program}\n")
        path.chmod(0o700)
    env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}",
               RWORKER_INVENTORY_DIRECTORY=str(root), RWORKER_EVENT_DIRECTORY=str(root))
    web_token = root / "web-token"
    fixture_token = "fixture" * 6
    web_token.write_text(fixture_token)
    origin = "https://rworker.example.invalid"
    archive = root / "rworker" / "job-logs" / "example-worker"
    archive.mkdir(parents=True)
    (archive / "compile").write_text("cached build")
    (archive / "archive-only").write_text("fixture cached log\n")
    (root / "rworker" / "example-worker.json").write_text(json.dumps({
        "ip": "127.0.0.1", "ips": {"netbird": "127.0.0.1"},
        "host_key": "fixture-host-key", "user": "rworker",
    }))
    env.update(RWORKER_WEB_TOKEN_FILE=str(web_token), RWORKER_WEB_ORIGIN=origin,
               RWORKER_WEB_PROXY_USER="operator", XDG_STATE_HOME=str(root),
               RWORKER_CONTROL_SOCKET=str(root / "control.sock"))
    command = [str(binary), "server", str(settings)]
    socket = root / "http.sock"

    def ls(*args):
        return json.loads(subprocess.check_output([*command, "ls", *args], env=env, timeout=15))

    def request(path, *args):
        response = subprocess.check_output([
            "curl", "--unix-socket", str(socket), "-si", *args, f"http://localhost{path}"
        ], timeout=5).decode(errors="replace")
        return response.split("\r\n\r\n", 1)

    with subprocess.Popen([*command, "refresh-inventory"], env=env) as cache:
        with subprocess.Popen([*command, "inventory-api", str(socket)], env=env) as api:
            try:
                workers = ls()
                assert workers[0]["name"] == "example-worker", workers
                events = json.loads(subprocess.check_output(
                    [*command, "lifecycle-events"], env=env, timeout=5
                ))
                assert [(row["kind"], row["target"]) for row in events] == [
                    ("worker-added", "example-worker")
                ]
                with ThreadPoolExecutor(8) as pool:
                    assert all(x == workers for x in pool.map(lambda _: ls(), range(12)))
                assert calls.read_text().splitlines() == ["read"]
                pause.touch()
                with ThreadPoolExecutor(1) as pool:
                    refreshing = pool.submit(ls, "--fresh")
                    deadline = time.monotonic() + 3
                    while not (root / "refresh").exists() and time.monotonic() < deadline:
                        time.sleep(0.01)
                    assert (root / "refresh").exists()
                    assert json.loads(request("/v1/workers")[1]) == workers
                    assert refreshing.result() == workers
                pause.unlink()
                assert calls.read_text().splitlines() == ["read", "read"]
                assert json.loads(subprocess.check_output(
                    [*command, "lifecycle-events"], env=env, timeout=5
                )) == events
                headers, body = request("/v1/workers")
                assert json.loads(body) == workers
                tag = next(line.split(": ", 1)[1] for line in headers.splitlines() if line.startswith("etag:"))
                assert "x-rworker-inventory-age-ms:" in headers
                conditional = request("/v1/workers", "-H", f"If-None-Match: {tag}")[0]
                assert conditional.startswith("HTTP/1.1 304"), conditional
                assert json.loads(request("/v1/workers/example-worker")[1]) == workers[0]
                verify_inventory_stream(binary, socket, env, workers)
                assert request("/v1/workers/other")[0].startswith("HTTP/1.1 404")
                if web_enabled:
                    headers, body = request("/")
                    assert headers.startswith("HTTP/1.1 200") and "content-security-policy:" in headers
                    assert "/assets/app.js" in body
                    assert request("/assets/app.js")[0].startswith("HTTP/1.1 200")
                    modules = request("/assets/modules/channel.js")
                    assert modules[0].startswith("HTTP/1.1 200") and "content-type: text/javascript" in modules[0].lower()
                    assert request("/assets/modules/missing.js")[0].startswith("HTTP/1.1 404")
                    assert request("/v1/ui/events")[0].startswith("HTTP/1.1 401")
                    assert request("/v1/ui/session", "-H", "Remote-User: visitor")[0].startswith("HTTP/1.1 403")
                    assert request("/v1/ui/session", "-H", "Remote-User: operator")[0].startswith("HTTP/1.1 200")
                    jobs = json.loads(request("/v1/ui/jobs", "-H", "Remote-User: operator")[1])["data"]
                    assert jobs == [
                        {"worker": "example-worker", "job": job, "state": "archived"}
                        for job in ("archive-only", "compile")
                    ]
                    verify_updates_stream(socket, origin, fixture_token)
                    verify_log_stream(socket, origin, "compile", 0x82, b"fixture log first\nfixture log second\n")
                    verify_log_stream(socket, origin, "archive-only", 0x81, b"fixture cached log")
                    assert json.loads(request("/v1/ui/jobs/example-worker", "-H", "Remote-User: operator")[1])["data"] == jobs
                    auth = ("-H", f"Authorization: Bearer {fixture_token}")
                    assert request("/v1/ui/unknown", *auth)[0].startswith("HTTP/1.1 404")
                    assert json.loads(request("/v1/ui/creates", *auth)[1]) == {"data": []}
                    assert request("/v1/ui/creates/none", *auth)[0].startswith("HTTP/1.1 404")
                    action = (*auth, "-H", "Content-Type: application/json", "--data", '{"action":"unknown"}')
                    assert request("/v1/ui/action", *action)[0].startswith("HTTP/1.1 403")
                    assert request("/v1/ui/action", *action, "-H", f"Origin: {origin}")[0].startswith("HTTP/1.1 400")
                    # One strict policy for the console; only the terminal document relaxes it.
                    assert "unsafe-inline" not in headers
                    terminal_headers = request("/terminal")[0]
                    assert "style-src-elem 'self' 'unsafe-inline'" in terminal_headers
                    assert "frame-ancestors 'self'" in terminal_headers
                    assert "content-encoding: br" in request("/assets/app.js", "-H", "Accept-Encoding: br")[0].lower()
                    operator = ("-H", "Remote-User: operator")
                    workers_headers = request("/v1/ui/workers", *operator)[0]
                    workers_tag = next(line.split(": ", 1)[1] for line in workers_headers.splitlines() if line.startswith("etag:"))
                    assert request("/v1/ui/workers", *operator, "-H", f"If-None-Match: {workers_tag}")[0].startswith("HTTP/1.1 304")
                else:
                    assert request("/")[0].startswith("HTTP/1.1 404")
                    assert request("/assets/app.js")[0].startswith("HTTP/1.1 404")
                    assert request("/v1/ui/events")[0].startswith("HTTP/1.1 404")
                cache.terminate()
                cache.wait(timeout=5)
                expired = time.time() - 31
                os.utime(root / "inventory.json", (expired, expired))
                assert request("/v1/workers")[0].startswith("HTTP/1.1 503")
                if web_enabled:
                    stale = json.loads(request("/v1/ui/workers", "-H", "Remote-User: operator")[1])
                    assert stale == {"data": workers, "stale": True}, stale
            finally:
                api.terminate()
                if cache.poll() is None:
                    cache.terminate()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rworker-inventory-") as directory:
        verify(Path(sys.argv[1]).resolve(strict=True), Path(directory), "--without-web" not in sys.argv[2:])
    print("Shared inventory refresh and HTTP status, ETag and age checks passed")
