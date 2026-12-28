# Routine scheduler

Open `docs/how-it-works.html` for an interactive explanation.

A Routine controller assigns containers to Routine agents. PostgreSQL stores desired workloads,
attempts and events. The local cluster has three separate Docker engines; stopping an agent
or disconnecting it does not stop its containers. The controller serves the dashboard at
<http://127.0.0.1:18080/>.

## Start the local cluster

Use Docker Compose v2 with BuildKit. Keep the Routine compiler checkout next to this directory
under the name `routine language`, or change the `language` build context in `compose.yaml`.
The Docker build uses that compiler for both Linux binaries.

```sh
# Once per new database; keep .env for subsequent starts.
(umask 077; for k in OPERATOR_TOKEN TOKEN_A TOKEN_B TOKEN_C; do
  echo "$k=$(openssl rand -hex 24)"
done > .env)
docker compose build controller
docker compose up -d
set -a; . ./.env; set +a
```

The dashboard shows servers, workloads and events as they change, and can deploy, scale and drain.
It takes the operator token and keeps it in page memory, so a reload asks again. The API accepts the same
token as a bearer credential. For example, deploy two containers:

```sh
curl -fsS -X PUT localhost:18080/services/web -H "Authorization: Bearer $OPERATOR_TOKEN" \
  -d '{"image":"busybox:1.36","args":["sleep","3600"],"cpu":100,"mem":32,"replicas":2}'
```

CPU is in thousandths of a core; memory is in MiB. Set `label` to require a matching node
label. Work spreads across eligible nodes, then prefers more free memory and finally node
name. Resource reservations remain charged until superseded containers disappear from inventory.

| Method | Path | Purpose |
|---|---|---|
| PUT | `/services/{name}` | Set service spec and replica count; zero scales to zero. |
| POST | `/jobs` | Submit a job; `Idempotency-Key` is its unique workload name. Reusing the key for a different spec fails. |
| PUT | `/nodes/{name}/drain` | Send `{"draining":true}` or `false`. Jobs finish; services move. |
| GET | `/cluster` | Everything the dashboard shows: servers, workloads, live attempts and the last 40 events. |
| GET | `/nodes`, `/workloads`, `/workloads/{name}`, `/workloads/{name}/events` | Inspect resources, placement, attempts, and history. |
| POST | `/agents/{name}/report` | Node-specific token. Send a full inventory and receive desired attempts. |

Agents report every five seconds. After 30 seconds of silence, service replicas can be
replaced. A job becomes `unknown`; only `retry_unknown:true` permits another attempt.
A network partition can temporarily produce an extra **service** replica. The returning
agent removes stale containers. A controller restart allows a fresh 30-second grace period.
Container names and labels identify attempts across agent restarts. Keep the engine's data
volume intact; disk loss is not equivalent to restarting an agent.

## Acceptance test

On a fresh cluster, **before** deploying the example above:

```sh
routine test tests
python3 tests/partition.py
```

The partition test submits two replicas and a job, disconnects the job's agent from the
control network, and completes the job inside its still-running engine. It checks replacement,
deduplication, the recovered exit code, and stale container removal. The test leaves the
cluster available for inspection. `docker compose stop` stops it without deleting its volumes.

This is a single-controller local showcase. Engines use privileged Docker-in-Docker on the
developer machine. The trust-authenticated database has a private Compose network, and only
the loopback dashboard/API port is published. Remote deployment needs encrypted authenticated
transport and database credentials. A running Docker process counts as running; application
readiness probes and traffic routing are outside this version.
