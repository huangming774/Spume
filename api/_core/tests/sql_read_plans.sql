-- psql -X -h 127.0.0.1 -p 55921 -U rustblog_test -d rustblog_sql_test -f api/_core/tests/sql_read_plans.sql
-- 仅限一次性本地库。相同数据与 SQL，仅改变索引；每条预热一次后取五次中位数。
\set ON_ERROR_STOP on
BEGIN;
DO $guard$
BEGIN
  IF current_database() <> 'rustblog_sql_test' OR current_user <> 'rustblog_test'
     OR inet_server_addr() IS DISTINCT FROM '127.0.0.1'::inet
     OR inet_server_port() IN (5432,6543) THEN
    RAISE EXCEPTION 'requires a disposable loopback database';
  END IF;
END
$guard$;
CREATE SCHEMA sql_probe;
SET LOCAL search_path = sql_probe;
SET LOCAL client_min_messages = warning;
SET LOCAL jit = off;
\ir ../migrations/001_init.sql

INSERT INTO users (email,password_hash)
SELECT i || '@example.test', 'unused' FROM generate_series(1,1000) i;
INSERT INTO ai_images (prompt,image_url,author,created_at)
SELECT repeat('p',100), 'https://example.test/' || i, (1+i%1000) || '@example.test',
       '2026-12-19 12:00+00'::timestamptz + i * interval '1 second'
FROM generate_series(1,100000) i;
INSERT INTO guestbook_messages (channel,parent_id,ip_hash,user_agent_hash,nickname,content,created_at,owner_read_at)
SELECT 'guestbook', CASE WHEN i%5=0 THEN 0 ELSE (i/5)*5 END,
       (i%500)::text, (i%7)::text, 'A', repeat('x',96),
       '2026-12-19 12:00+00'::timestamptz + i * interval '1 minute',
       CASE WHEN i%500=0 THEN NULL ELSE now() END
FROM generate_series(1,100000) i;
ANALYZE users;
ANALYZE ai_images;
ANALYZE guestbook_messages;

CREATE FUNCTION probe(statement text) RETURNS text LANGUAGE plpgsql AS $body$
DECLARE
  p json;
  ms float8[] := '{}';
  buffers int;
BEGIN
  FOR t IN 1..6 LOOP
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || statement INTO p;
    IF t > 1 THEN ms := array_append(ms, (p->0->>'Execution Time')::float8); END IF;
  END LOOP;
  buffers := (p->0->'Plan'->>'Shared Hit Blocks')::int + (p->0->'Plan'->>'Shared Read Blocks')::int;
  RETURN format('%s ms | %s buffers | %s rows',
    (SELECT percentile_disc(.5) WITHIN GROUP (ORDER BY x) FROM unnest(ms) x),
    buffers, p->0->'Plan'->>'Actual Rows');
END
$body$;

CREATE TEMP TABLE probes (name text, statement text);
INSERT INTO probes VALUES
('gallery',$q$
  SELECT g.id, g.prompt, g.image_url, g.size, g.created_at,
         COALESCE(u.email, ''), COALESCE(u.display_name, ''), g.author
  FROM ai_images g LEFT JOIN users u ON u.email = g.author
  WHERE (g.created_at, g.id) < ('2026-12-20 00:00+00',43200)
  ORDER BY g.created_at DESC, g.id DESC LIMIT 61
$q$),
('unread',$q$
  SELECT gm.id, gm.channel, gm.nickname, gm.content, gm.contact_email,
         COALESCE(u.email, ''), gm.created_at, gm.extra::text
  FROM guestbook_messages gm LEFT JOIN users u ON u.id = gm.user_id
  WHERE gm.status = 'visible' AND gm.owner_read_at IS NULL ORDER BY gm.id DESC LIMIT 30
$q$),
('guest rate',$q$
  SELECT count(*) FILTER (WHERE created_at >= '2027-02-26 11:00+00'),
         count(*) FILTER (WHERE created_at >= '2027-02-26 00:00+00')
  FROM guestbook_messages WHERE ip_hash = '47' AND user_agent_hash = '1'
    AND is_login_user = false AND created_at >= '2027-02-26 00:00+00'
$q$),
('thread count',$q$
  SELECT count(*) FROM guestbook_messages
  WHERE channel = 'guestbook' AND parent_id = 0 AND status = 'visible'
$q$),
('thread rejoin',$q$
  WITH RECURSIVE tree(msg_id,path) AS (
    (SELECT id, ARRAY[id] FROM guestbook_messages
     WHERE channel = 'guestbook' AND parent_id = 0 AND status = 'visible'
     ORDER BY id DESC LIMIT 20 OFFSET 0)
    UNION ALL
    SELECT m.id, t.path || m.id FROM tree t
    JOIN guestbook_messages m ON m.parent_id = t.msg_id AND m.channel = 'guestbook'
    WHERE m.status = 'visible' AND cardinality(t.path) <= 256 AND NOT m.id = ANY(t.path)
  )
  SELECT id, parent_id, nickname, avatar, content, ip_region, is_login_user, is_admin_user,
         status, ip_masked, user_agent_hash, created_at, extra::text, ua_os, ua_browser
  FROM tree JOIN guestbook_messages ON id = msg_id
  ORDER BY CASE WHEN parent_id = 0 THEN id END DESC NULLS LAST, id ASC
$q$),
('thread inline',$q$
  WITH RECURSIVE messages AS NOT MATERIALIZED (
    SELECT id, parent_id, nickname, avatar, content, ip_region, is_login_user, is_admin_user,
           status, ip_masked, user_agent_hash, created_at, extra::text, ua_os, ua_browser
    FROM guestbook_messages WHERE channel = 'guestbook' AND status = 'visible'
  ), tree AS (
    (SELECT m.*, ARRAY[m.id] AS path FROM messages m WHERE m.parent_id = 0
     ORDER BY m.id DESC LIMIT 20 OFFSET 0)
    UNION ALL
    SELECT m.*, t.path || m.id FROM tree t
    JOIN messages m ON m.parent_id = t.id
    WHERE cardinality(t.path) <= 256 AND NOT m.id = ANY(t.path)
  )
  SELECT id, parent_id, nickname, avatar, content, ip_region, is_login_user, is_admin_user,
         status, ip_masked, user_agent_hash, created_at, extra::text, ua_os, ua_browser
  FROM tree ORDER BY CASE WHEN parent_id = 0 THEN id END DESC NULLS LAST, id ASC
$q$);
INSERT INTO probes SELECT 'thread page', replace(statement,'tree JOIN guestbook_messages ON id = msg_id',
    'guestbook_messages WHERE id = ANY(ARRAY(SELECT msg_id FROM tree))')
FROM probes WHERE name = 'thread rejoin';
INSERT INTO probes SELECT 'thread max', replace(statement,'LIMIT 20','LIMIT 50')
FROM probes WHERE name = 'thread page';

CREATE TEMP TABLE baseline AS SELECT name, probe(statement) AS before FROM probes;
\ir ../migrations/002_read_indexes.sql
SELECT name, before, probe(statement) AS after FROM probes JOIN baseline USING (name);
-- 可选：psql -v details=1 查看建索引后的完整节点和实际访问行数。
\if :{?details}
SELECT 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF) ' || statement
FROM probes WHERE name IN ('thread page','thread max','thread count') \gexec
\endif
ROLLBACK;
