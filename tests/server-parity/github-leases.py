"""Exercise dispatch, signed runner claims and cancellation with fake CI providers."""
import base64
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def exercise(binary, root, provider, runner_pin=None, prebuilt=False):
    gitlab = provider == "gitlab"
    runner = "gl-linux-x64" if gitlab else "linux-arm64"
    profile = "gl-x86_64" if gitlab else "gh-aarch64"
    if prebuilt:
        runner += "-lease"
        profile += "-lease"
    token_file = root / "token"
    token_file.write_text("fake-provider-credential")
    config = root / "config.json"
    state = root / "leases"
    settings = {
        "githubActions": {
            "repository": "example/project",
            "repositoryId": "123456",
            "tokenFile": str(token_file),
            "stateDirectory": str(state),
        },
    }
    if gitlab:
        settings = {"gitlabCi": {
            "instance": "https://gitlab.example.com",
            "project": "example/project",
            "projectId": 123456,
            "tokenFile": str(token_file),
            "stateDirectory": str(state),
        }}
    if runner_pin is not None:
        settings["gitlabCi"]["runnerId"] = runner_pin
    jwt_key = root / "niks3.pem"
    subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(jwt_key)], check=True)
    settings["niks3"] = {
        "signingKeyFile": str(jwt_key), "keyId": "fixture", "issuer": "fixture-issuer",
        "audience": "fixture-audience", "serverUrl": "https://cache.example.invalid",
    }
    openstack_secret = root / "openstack.json"
    openstack_secret.write_text(json.dumps({"fixture": {"data": {
        "auth_url": "https://openstack.example.invalid", "region": "fixture",
        "application_credential_id": "fixture", "application_credential_secret": "fixture",
    }}}))
    settings.update(adhocPrefix="fixture-", openstackSecretFile=str(openstack_secret), openstackSecretName="fixture")
    openstack = root / "openstack"
    openstack.write_text(f"#!{sys.executable}\nprint('[]')\n")
    openstack.chmod(0o700)
    config.write_text(json.dumps(settings))
    key = root / "signing.pem"
    subprocess.run(
        ["openssl", "genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", key],
        check=True, stderr=subprocess.DEVNULL,
    )
    modulus = subprocess.check_output(["openssl", "rsa", "-in", key, "-noout", "-modulus"], text=True)
    modulus = bytes.fromhex(modulus.strip().split("=", 1)[1])
    (root / "jwks").write_text(json.dumps({
        "keys": [{"kid": "fixture", "kty": "RSA", "n": b64(modulus), "e": "AQAB"}],
    }))
    fake = root / "curl"
    fake.write_text(f"#!{sys.executable}\n" + """
import json
import os
from pathlib import Path
import sys

root = Path(os.environ["RWORKER_GITHUB_FIXTURE"])
config = dict(line.strip().split(" = ", 1) for line in sys.stdin if not line.startswith("header"))
url = json.loads(config["url"])
if url == "https://api.github.com/repos/example/project":
    print(json.dumps({"private": (root / "private").exists()}))
elif url.endswith(("/jwks", "/oauth/discovery/keys")):
    print((root / "jwks").read_text())
elif url.endswith("/dispatches"):
    dispatch = json.loads(json.loads(config["data-raw"]))
    assert dispatch["return_run_details"] is True
    assert dispatch["ref"] == "main"
    assert dispatch["inputs"]["profile"] == "linux-arm64"
    assert set(dispatch["inputs"]) == {"job_id", "profile"}
    print('{"workflow_run_id": 42}')
elif url.endswith("/runs/42/attempts/1/jobs"):
    print('{"jobs":[{"id":77,"name":"build"}]}')
elif url.endswith("/runs/42"):
    cancelled = (root / "cancelled").exists()
    print(json.dumps({
        "status": "completed" if cancelled else "in_progress" if (root / "started").exists() else "queued",
        "conclusion": "cancelled" if cancelled else None,
    }))
elif url == "https://gitlab.example.com/api/v4/projects/123456/pipeline":
    dispatch = json.loads(json.loads(config["data-raw"]))
    assert dispatch["ref"] == "main"
    assert dispatch["inputs"]["profile"] == os.environ["RWORKER_GITLAB_FIXTURE_PROFILE"]
    assert set(dispatch["inputs"]) == {"job_id", "profile"}
    print('{"id": 42}')
elif url.endswith("/pipelines/42"):
    print(json.dumps({"status": "canceled" if (root / "cancelled").exists() else
                     "running" if (root / "started").exists() else "pending"}))
elif url.endswith(("/runs/42/cancel", "/pipelines/42/cancel")):
    (root / "cancelled").touch()
else:
    sys.exit(22)
""")
    fake.chmod(0o700)
    console_key = "ssh-ed25519 " + base64.b64encode(bytes([1]) * 32).decode()
    (root / "rworker-web-worker-public-key").write_text(console_key + "\n")
    environment = dict(
        os.environ, PATH=f"{root}:{os.environ['PATH']}", RWORKER_GITHUB_FIXTURE=str(root),
        RWORKER_GITLAB_FIXTURE_PROFILE=runner, CREDENTIALS_DIRECTORY=str(root), RWORKER_WEB_WORKER_OWNER="operator",
    )
    command = [binary, "server", config]

    def control(*args):
        return json.loads(subprocess.check_output([*command, *args], env=environment))

    if gitlab:
        profiles = control("profiles")
        assert [row["name"] for row in profiles] == ["gl-x86_64", "gl-x86_64-lease"]
        assert profiles[0]["image_tags"] == ["gitlab-ci", "gitlab"]
        cache = root / "inventory"
        cache.mkdir()
        (cache / "profiles.json").write_text(json.dumps([{"name": "standard"}]))
        cached = json.loads(subprocess.check_output(
            [*command, "profiles"],
            env=dict(environment, RWORKER_INVENTORY_DIRECTORY=str(cache)),
        ))
        assert [row["name"] for row in cached] == ["gl-x86_64", "gl-x86_64-lease"]
    else:
        profiles = control("profiles", "--details")
        assert {row["name"] for row in profiles} == {"gh-aarch64", "gh-x86_64"}
        assert all("vcpus" not in row and row["image_tags"] == ["github-actions"] for row in profiles)

    public_key = "ssh-ed25519 " + base64.b64encode(bytes(32)).decode()
    creator = {
        "agent": "codex", "agent_id": "codex:fixture", "agent_pid": "42",
        "agent_session": "fixture-session", "topic": "fixture build", "cwd": "/a dir",
    }
    meta = [part for key, value in creator.items() for part in ("--meta", f"{key}={value}")]
    lease = control(f"{provider}-up", runner, "2m", public_key, "operator@fixture", "", *meta)
    assert {key: lease[key] for key in creator} == creator
    assert lease["run_id"] == 42 and lease["state"] == "queued"
    ident = lease["id"]
    assert len(ident) == 32
    suffix = lease["worker_suffix"]
    assert len(suffix) == 8
    agent_id = f"glci-{ident}" if gitlab else ident
    if gitlab:
        assert lease["run_url"] == "https://gitlab.example.com/example/project/-/pipelines/42"
    assert control(f"{provider}-status", ident)["workflow"]["status"] == "queued"
    (root / "started").touch()
    assert control(f"{provider}-status", ident)["workflow"]["status"] == "in_progress"
    api = root / "agent.sock"

    def jwt(run_id, **overrides):
        now = int(time.time())
        claims = dict(
            iss="https://token.actions.githubusercontent.com", aud="rworker-job",
            nbf=now - 30, exp=now + 60, repository="example/project",
            repository_id="123456", workflow_ref="example/project/.github/workflows/rworker-job.yaml@refs/heads/main",
            ref="refs/heads/main", event_name="workflow_dispatch", runner_environment="github-hosted",
            run_id=str(run_id), run_attempt="1",
        )
        if gitlab:
            claims = dict(
                iss="https://gitlab.example.com", aud="rworker-job",
                nbf=now - 30, exp=now + 60, job_project_id="123456",
                job_project_path="example/project", pipeline_id=str(run_id), job_id="77",
                pipeline_source="api", ref_path="refs/heads/main", ref_protected="true",
                runner_id=99,
                ci_config_ref_uri="gitlab.example.com/example/project//.gitlab-ci.yml@refs/heads/main",
            )
        claims.update(overrides)
        data = ".".join(b64(json.dumps(value).encode()) for value in (
            {"alg": "RS256", "kid": "fixture"}, claims,
        ))
        signature = subprocess.check_output(
            ["openssl", "dgst", "-sha256", "-sign", key], input=data.encode(),
        )
        return f"{data}.{b64(signature)}"

    def post(route, bearer, data):
        body = json.dumps(data).encode()
        request = (
            f"POST /v1/agent/jobs/{agent_id}/{route} HTTP/1.1\r\n"
            f"Host: localhost\r\nConnection: close\r\nAuthorization: Bearer {bearer}\r\n"
            f"Content-Length: {len(body)}\r\n\r\n"
        ).encode() + body
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(5)
            client.connect(str(api))
            client.sendall(request)
            with client.makefile("rb") as stream:
                headers, _, response = stream.read().partition(b"\r\n\r\n")
        return int(headers.split()[1]), json.loads(response) if response else None

    with subprocess.Popen([*command, "github-agent-api", api], env=environment) as server:
        try:
            for _ in range(100):
                if api.exists():
                    break
                assert server.poll() is None
                time.sleep(0.05)
            details = {"profile": runner, "architecture": "x86_64" if gitlab else "aarch64",
                       "capabilities": ["kvm"]}
            disk = {"total_bytes": 145 << 30}
            details["disk"] = disk
            assert post("claim", jwt(41), details)[0] == 403
            if gitlab:
                for wrong in ({"runner_id": 0}, {"job_project_id": "9876"},
                              {"ref_protected": "false"}, {"pipeline_source": "push"}):
                    assert post("claim", jwt(42, **wrong), details)[0] == 403
                if runner_pin is not None:
                    assert post("claim", jwt(42, runner_id=100), details)[0] == 403
            runner_id = 100 if gitlab and runner_pin is None else 99
            status, result = post("claim", jwt(42, runner_id=runner_id) if gitlab else jwt(42), details)
            assert status == 200
            assert result["public_key"].splitlines() == [
                public_key,
                "no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc " + console_key,
            ]
            profiles = {profile["name"]: profile for profile in control("profiles")}
            assert profiles[profile]["disk_total_bytes"] == disk["total_bytes"]
            if not gitlab:
                assert "disk_total_bytes" not in profiles["gh-x86_64"]
            bearer = result["token"]
            assert post("claim", jwt(42), details)[0] == 403
            endpoint = {"port": 22223, "host_key": public_key}
            assert post("ready", "0" * 64, endpoint)[0] == 403
            assert post("ready", bearer, endpoint)[0] == 204
            if not gitlab:
                control("github-reap")
            ready = control(f"{provider}-status", suffix)
            assert ready["run_id"] == 42 and ready["job_id"] == 77
            assert ready["job_url"].endswith("/77")
            assert ready["state"] == "ready" and ready["endpoint"] == endpoint and ready["kvm"]
            assert "token_hash" not in ready
            assert {key: ready[key] for key in creator} == creator
            name = ("glci-" if gitlab else "gha-") + suffix
            row = next(row for row in control("ls") if row["name"] == name)
            assert {key: row[key] for key in creator} == creator
            issued = control("niks3-token", name, "--owner", "operator@fixture")["niks3_token"]
            assert issued["ok"] and issued["expires_at"] == ready["expires_at"]
            assert issued["server_url"] == "https://cache.example.invalid"
            claims = json.loads(base64.urlsafe_b64decode(issued["token"].split(".")[1] + "=="))
            assert claims["sub"] == f"rworker:{name}" and claims["exp"] == ready["expires_at"]
            for refused in (["--owner", "someone@else"], []):
                refusal = subprocess.run([*command, "niks3-token", name, *refused],
                                         env=environment, capture_output=True, text=True)
                assert refusal.returncode != 0 and "different operator" in refusal.stderr, refusal.stderr
            assert control("niks3-token", name, "--owner", "someone@else", "--force")["niks3_token"]["ok"]
            unconfigured = dict(settings)
            unconfigured.pop("niks3")
            (root / "plain.json").write_text(json.dumps(unconfigured))
            plain = json.loads(subprocess.check_output(
                [binary, "server", root / "plain.json", "niks3-token", name, "--owner", "operator@fixture"],
                env=environment))
            assert plain["niks3_token"] == {"ok": False, "error": "not-configured"}
            legacy = "a" * 32
            legacy_dir = state / legacy
            legacy_dir.mkdir()
            (legacy_dir / "lock").touch()
            legacy_record = {key: value for key, value in ready.items() if key != "worker_suffix" and (key not in creator or key == "topic")}
            (legacy_dir / "lease.json").write_text(json.dumps(dict(legacy_record, id=legacy)))
            legacy_status = control(f"{provider}-status", legacy)
            assert "worker_suffix" not in legacy_status and "agent_id" not in legacy_status
            assert legacy_status["topic"] == creator["topic"]
            assert control(f"{provider}-down", suffix, "operator@fixture")["state"] == "cancelling"
            assert post("heartbeat", bearer, {})[0] == 403
            ended = control(f"{provider}-status", ident)
            assert ended["state"] == "ended" and ended["workflow"]["conclusion"] == ("canceled" if gitlab else "cancelled")

            (root / "cancelled").unlink()
            (root / "started").unlink()
            queued = control(f"{provider}-up", runner, "2m", public_key, "operator@fixture", "queued")
            assert queued["topic"] == "queued" and "agent_id" not in queued
            record = state / queued["id"] / "lease.json"
            queued["expires_at"] = int(time.time()) - 60  # expired, but not old enough to be pruned
            record.write_text(json.dumps(queued))
            control(f"{provider}-reap")
            assert (root / "cancelled").exists()
            assert control(f"{provider}-status", queued["id"])["state"] == "ended"
        finally:
            server.terminate()


if __name__ == "__main__":
    for provider, runner_pin, prebuilt in (("github", None, False), ("gitlab", None, False), ("gitlab", 99, True)):
        with tempfile.TemporaryDirectory() as directory:
            exercise(str(Path(sys.argv[1]).resolve()), Path(directory), provider, runner_pin, prebuilt)
