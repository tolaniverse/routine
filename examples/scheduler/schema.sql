CREATE TABLE nodes (
  name text PRIMARY KEY, token text NOT NULL UNIQUE CHECK (token <> ''),
  boot text, seq bigint NOT NULL DEFAULT -1, seen timestamptz,
  draining boolean NOT NULL DEFAULT false, label text NOT NULL DEFAULT '',
  cpu integer NOT NULL DEFAULT 0, mem integer NOT NULL DEFAULT 0
);
CREATE TABLE retired_boots (node text, boot text, PRIMARY KEY(node,boot));
CREATE TABLE workloads (
  name text PRIMARY KEY CHECK (name ~ '^[a-z][a-z0-9-]{0,62}$'),
  kind text NOT NULL CHECK (kind IN ('service','job')),
  spec jsonb NOT NULL, replicas integer NOT NULL CHECK (replicas BETWEEN 0 AND 100),
  generation integer NOT NULL DEFAULT 1, reason text NOT NULL DEFAULT ''
);
CREATE TABLE attempts (
  id bigserial PRIMARY KEY, workload text NOT NULL REFERENCES workloads,
  slot integer NOT NULL, generation integer NOT NULL, node text NOT NULL REFERENCES nodes,
  spec jsonb NOT NULL, state text NOT NULL DEFAULT 'assigned', exit_code integer,
  current boolean NOT NULL DEFAULT true
);
CREATE UNIQUE INDEX active_slot ON attempts(workload,slot) WHERE current;
CREATE INDEX node_inventory ON attempts(node,state);
CREATE TABLE events (id bigserial PRIMARY KEY, workload text, attempt bigint, detail text,
                     at timestamptz NOT NULL DEFAULT now());
CREATE INDEX workload_events ON events(workload,id);
CREATE TABLE controller_epoch (singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
                              started timestamptz NOT NULL);
CREATE FUNCTION record_attempt() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO events(workload,attempt,detail) VALUES(NEW.workload,NEW.id,NEW.state || ' on ' || NEW.node);
  RETURN NEW;
END $$;
CREATE TRIGGER attempt_event AFTER INSERT OR UPDATE OF state ON attempts
FOR EACH ROW EXECUTE FUNCTION record_attempt();

CREATE FUNCTION submit(n text,k text,b jsonb) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE old workloads; count_slots integer; s jsonb;
BEGIN
  PERFORM pg_advisory_xact_lock(7214);
  count_slots := CASE WHEN k='job' THEN 1 ELSE coalesce((b->>'replicas')::int,1) END;
  s := jsonb_build_object('image',b->>'image','args',coalesce(b->'args','[]'),
    'cpu',(b->>'cpu')::int,'mem',(b->>'mem')::int,'label',coalesce(b->>'label',''),
    'retry_unknown',coalesce((b->>'retry_unknown')::boolean,false));
  IF NOT coalesce(s->>'image' ~ '^[a-zA-Z0-9][a-zA-Z0-9./:@_-]{0,254}$',false)
    OR NOT coalesce((s->>'cpu')::int BETWEEN 10 AND 1000000,false)
    OR NOT coalesce((s->>'mem')::int BETWEEN 6 AND 10000000,false)
    OR jsonb_typeof(s->'args') <> 'array'
    OR EXISTS(SELECT FROM jsonb_array_elements(s->'args') a WHERE jsonb_typeof(a)<>'string')
  THEN RAISE EXCEPTION 'invalid workload spec'; END IF;
  SELECT * INTO old FROM workloads WHERE name=n;
  IF FOUND AND (old.kind<>k OR (k='job' AND old.spec<>s)) THEN
    RAISE EXCEPTION 'name already used with different spec';
  END IF;
  INSERT INTO workloads(name,kind,spec,replicas) VALUES(n,k,s,count_slots)
  ON CONFLICT(name) DO UPDATE SET generation=workloads.generation+(workloads.spec<>excluded.spec)::int,
    spec=excluded.spec,replicas=excluded.replicas;
  RETURN jsonb_build_object('name',n);
END $$;

CREATE FUNCTION reconcile() RETURNS void LANGUAGE plpgsql AS $$
DECLARE w workloads; i integer; dest text;
BEGIN
  PERFORM pg_advisory_xact_lock(7214);
  UPDATE attempts a SET state='unknown'
    FROM nodes n WHERE a.node=n.name AND greatest(n.seen,(SELECT started FROM controller_epoch)) < now()-interval '30 seconds'
      AND a.current AND a.state IN ('assigned','running');
  UPDATE attempts a SET current=false,state='superseded'
    FROM workloads w2,nodes n WHERE w2.name=a.workload AND n.name=a.node AND a.current AND
    ((w2.kind='service' AND (a.slot>w2.replicas OR a.generation<>w2.generation
       OR n.draining OR a.state IN ('unknown','succeeded','failed')))
      OR (w2.kind='job' AND a.state='unknown' AND (w2.spec->>'retry_unknown')::boolean));
  FOR w IN SELECT * FROM workloads ORDER BY name LOOP
    UPDATE workloads SET reason='' WHERE name=w.name AND reason<>'';
    FOR i IN 1..w.replicas LOOP
      CONTINUE WHEN EXISTS(SELECT FROM attempts WHERE current AND workload=w.name AND slot=i);
      SELECT n.name INTO dest FROM nodes n LEFT JOIN attempts a ON a.node=n.name
        AND a.state IN ('assigned','running','unknown','superseded')
        WHERE NOT n.draining AND n.seen>=now()-interval '30 seconds'
        AND n.seen >= (SELECT started FROM controller_epoch)
        AND (w.spec->>'label'='' OR n.label=w.spec->>'label')
        GROUP BY n.name HAVING n.mem-coalesce(sum((a.spec->>'mem')::int),0)>=(w.spec->>'mem')::int
          AND n.cpu-coalesce(sum((a.spec->>'cpu')::int),0)>=(w.spec->>'cpu')::int
        ORDER BY count(a.id) FILTER(WHERE a.workload=w.name),
          n.mem-coalesce(sum((a.spec->>'mem')::int),0) DESC,n.name LIMIT 1;
      IF dest IS NULL THEN
        UPDATE workloads SET reason='No reporting, undrained node matches the label and free CPU/memory request'
          WHERE name=w.name;
        EXIT;
      END IF;
      INSERT INTO attempts(workload,slot,generation,node,spec) VALUES(w.name,i,w.generation,dest,w.spec);
    END LOOP;
  END LOOP;
END $$;

CREATE FUNCTION report(n text, credential text,b jsonb) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE agent nodes; item jsonb; result jsonb; boot_id text := b->>'boot'; sequence_no bigint := (b->>'seq')::bigint;
BEGIN
  PERFORM pg_advisory_xact_lock(7214);
  SELECT * INTO agent FROM nodes WHERE name=n AND token=credential;
  IF NOT FOUND THEN RAISE EXCEPTION 'unauthorized'; END IF;
  IF boot_id IS NULL OR boot_id='' OR sequence_no IS NULL OR sequence_no<0
    OR jsonb_typeof(b->'inventory') IS DISTINCT FROM 'array' THEN RAISE EXCEPTION 'invalid report'; END IF;
  IF EXISTS(SELECT FROM retired_boots WHERE node=n AND boot=boot_id)
    OR (agent.boot=boot_id AND sequence_no<agent.seq) THEN RAISE EXCEPTION 'stale report'; END IF;
  IF agent.boot IS DISTINCT FROM boot_id OR sequence_no>agent.seq THEN
    IF agent.boot IS NOT NULL AND agent.boot<>boot_id THEN
      INSERT INTO retired_boots VALUES(n,agent.boot);
    END IF;
    UPDATE nodes SET boot=boot_id,seq=sequence_no,seen=now(),cpu=(b->>'cpu')::int,
      mem=(b->>'mem')::int,label=b->>'label' WHERE name=n;
    FOR item IN SELECT value FROM jsonb_array_elements(b->'inventory') LOOP
      IF item->>'state' NOT IN ('running','succeeded','failed') THEN RAISE EXCEPTION 'invalid observation'; END IF;
      UPDATE attempts SET state=item->>'state',exit_code=(item->>'exit_code')::int
        WHERE id=(item->>'id')::bigint AND node=n AND current AND state IN ('assigned','running','unknown')
        AND state<>item->>'state';
    END LOOP;
    UPDATE attempts SET state='stopped' WHERE node=n AND state='superseded'
      AND NOT EXISTS(SELECT FROM jsonb_array_elements(b->'inventory') x WHERE (x->>'id')::bigint=attempts.id);
    UPDATE attempts SET state='unknown' WHERE node=n AND state='running'
      AND NOT EXISTS(SELECT FROM jsonb_array_elements(b->'inventory') x WHERE (x->>'id')::bigint=attempts.id);
  END IF;
  PERFORM reconcile();
  SELECT coalesce(jsonb_agg(spec || jsonb_build_object('id',id,'state',state) ORDER BY id),'[]') INTO result
    FROM attempts WHERE node=n AND current AND state IN ('running','assigned','unknown');
  RETURN result;
END $$;

CREATE VIEW node_status AS SELECT name,label,cpu,mem,draining,seen,
  coalesce(seen>=now()-interval '30 seconds',false) AS reachable FROM nodes;
