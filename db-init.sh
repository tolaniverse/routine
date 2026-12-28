#!/bin/sh
set -eu
psql -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" \
  -v a="$TOKEN_A" -v b="$TOKEN_B" -v c="$TOKEN_C" <<'SQL'
INSERT INTO nodes(name,token) VALUES('a',:'a'),('b',:'b'),('c',:'c');
SQL
