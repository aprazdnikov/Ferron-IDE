#!/bin/sh
set -eu

tests=$(CDPATH= cd "$(dirname "$0")" && pwd)
profile="$tests/../profiles/sql"
project=$(mktemp -d "${TMPDIR:-/tmp}/ferron-sql.XXXXXXXX")
cd "$project"
mkdir .zed
uv venv --python "${PYTHON:-python3}" --no-python-downloads .venv
uv pip install --python .venv/bin/python --link-mode=copy --only-binary :all: -r "$profile/requirements.txt"
cp "$profile"/settings.json "$profile"/tasks.json "$profile"/ferron_sql.py "$profile"/ferron_database.py .zed/
unset FERRON_SQLITE ZED_SELECTED_TEXT PGSERVICE PGSERVICEFILE
cat >seed.sql <<'SQL'
CREATE TABLE products (id INTEGER PRIMARY KEY, name TEXT NOT NULL, price INTEGER NOT NULL);
CREATE TABLE variants (
    product INTEGER, variant INTEGER, "label%" TEXT DEFAULT 'new',
    total INTEGER GENERATED ALWAYS AS (product+variant) STORED,
    PRIMARY KEY (product, variant)
);
CREATE TABLE stock (
    product INTEGER, variant INTEGER, location TEXT UNIQUE, quantity INTEGER CHECK (quantity >= 0),
    FOREIGN KEY(product,variant) REFERENCES variants(product,variant) ON DELETE CASCADE
);
CREATE INDEX stock_available ON stock (quantity DESC) WHERE quantity > 0;
CREATE VIEW product_view AS SELECT * FROM products;
CREATE TABLE notes (body TEXT);
CREATE TABLE tree_nodes (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES tree_nodes);
INSERT INTO products VALUES (1, 'Tea', 7), (2, 'Coffee', 12), (3, 'Cocoa', 9);
SQL
cat >query.sql <<'SQL'
select id, name, price from products where price >= 9 order by price;
SQL
cat >update.sql <<'SQL'
UPDATE products SET price = 10 WHERE id = 3;
SQL
.venv/bin/python - <<'PY'
import sqlite3
from pathlib import Path
with sqlite3.connect("demo.sqlite3") as db:
    db.executescript(Path("seed.sql").read_text())
PY

case "${1:-}" in
    --postgres)
        mkdir socket
        container=$(docker run --rm -d --network none -v "$project/socket:/var/run/postgresql" \
            -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=ferron_test \
            postgres:18.6-alpine -c listen_addresses=)
        trap 'docker stop -t 3 "$container" >/dev/null' EXIT
        ready=false
        for attempt in $(seq 1 60); do
            docker inspect "$container" >/dev/null
            if docker exec "$container" grep -qx postgres /proc/1/comm &&
                docker exec "$container" pg_isready -U postgres -d ferron_test >/dev/null; then
                ready=true
                break
            fi
            sleep 1
        done
        if [ "$ready" != true ]; then
            docker logs "$container" >&2
            exit 1
        fi
        docker exec -i "$container" psql -U postgres -d ferron_test -v ON_ERROR_STOP=1 <seed.sql
        export PGSERVICEFILE="$project/pg_service.conf" PGSERVICE=ferron_test
        printf '[ferron_test]\nhost=%s/socket\nuser=postgres\ndbname=ferron_test\n' "$project" >"$PGSERVICEFILE"
        ;;
    "") ;;
    *) echo "Usage: $0 [--postgres]" >&2; exit 2 ;;
esac
.venv/bin/python "$tests/f5-sql.py"
ZED_FILE="$project/query.sql" .venv/bin/python .zed/ferron_sql.py sqlite read
printf '%s\n' "$project"
