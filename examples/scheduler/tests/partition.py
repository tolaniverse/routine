"""Exercise the Compose cluster through the operator API and real Docker engines."""
import json
import os
import subprocess
import time
import uuid
from urllib.request import Request, urlopen


def command(*args):
    return subprocess.check_output(args, text=True).strip()


def api(path, method="GET", payload=None, idem=None):
    headers = {"Authorization": "Bearer " + os.environ["OPERATOR_TOKEN"]}
    if idem:
        headers["Idempotency-Key"] = idem
    body = json.dumps(payload).encode() if payload is not None else None
    request = Request("http://127.0.0.1:18080" + path, body, headers, method=method)
    with urlopen(request, timeout=10) as response:
        return json.load(response)


def until(description, check, timeout=100):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(1)
    raise AssertionError("timed out: " + description)


def attempts(name):
    return api("/workloads/" + name)["attempts"]


def running(name):
    return [a for a in attempts(name) if a["current"] and a["state"] == "running"]


if __name__ == "__main__":
    until("all three agents ready", lambda: len([n for n in api("/nodes") if n["reachable"]]) == 3)
    if api("/workloads"):
        raise SystemExit("partition test requires a fresh demo cluster")
    suffix = uuid.uuid4().hex[:8]
    web, job = "web-" + suffix, "job-" + suffix
    spec = {"image": "busybox:1.36", "cpu": 100, "mem": 32}
    api("/services/" + web, "PUT", dict(spec, replicas=2, args=["sleep", "3600"]))
    until("two service replicas", lambda: len(running(web)) == 2)
    hosts = {a["node"] for a in running(web)}
    assert len(hosts) == 2
    spare, = {"a", "b", "c"} - hosts
    api("/nodes/" + spare + "/drain", "PUT", {"draining": True})
    job_spec = dict(spec, args=["sh", "-c", "while [ ! -e /tmp/finish ]; do sleep 1; done; exit 7"])
    api("/jobs", "POST", job_spec, job)
    api("/jobs", "POST", job_spec, job)
    original, = until("job running", lambda: running(job))
    node = original["node"]
    assert node in hosts
    api("/nodes/" + spare + "/drain", "PUT", {"draining": False})
    agent = command("docker", "compose", "ps", "-q", "agent-" + node)
    network, = json.loads(command("docker", "inspect", "-f", "{{json .NetworkSettings.Networks}}", agent))
    old, = [a for a in running(web) if a["node"] == node]
    command("docker", "network", "disconnect", network, agent)
    try:
        until("lost service replaced", lambda: len(running(web)) == 2 and node not in {a["node"] for a in running(web)})
        only, = attempts(job)
        assert only["id"] == original["id"] and only["state"] == "unknown"
        engine = ["docker", "compose", "exec", "-T", "engine-" + node, "docker"]
        assert command(*engine, "inspect", "-f", "{{.State.Running}}", "attempt-" + str(old["id"])) == "true"
        command(*engine, "exec", "attempt-" + str(only["id"]), "touch", "/tmp/finish")
    finally:
        command("docker", "network", "connect", network, agent)
    until("original job exit reported", lambda: attempts(job)[0]["exit_code"] == 7)
    assert len(attempts(job)) == 1
    until("superseded replica removed", lambda: any(a["id"] == old["id"] and a["state"] == "stopped" for a in attempts(web)))
    print("PASS: replica replaced during partition; job ran once, exit 7 recovered; old replica removed")
