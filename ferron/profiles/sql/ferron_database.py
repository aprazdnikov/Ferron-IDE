"""Database operations shared by the SQL tasks and the embedded panel worker."""

import hashlib
import json
import re
import sqlite3
import sys
import time
from contextlib import closing
from pathlib import Path

LIMIT = 100
SCHEMA_LIMIT = 5000
SQLITE_SCHEMA = """
SELECT 'main' AS schema_name, m.name AS object_name, m.type AS kind,
       c.name AS column_name, c.type AS data_type, c.pk AS primary_key
FROM sqlite_schema AS m JOIN pragma_table_xinfo(m.name) AS c
WHERE c.hidden<>1 AND m.type IN ('table','view') AND m.name NOT GLOB 'sqlite_*'
ORDER BY m.name, c.cid
"""
POSTGRES_SCHEMA = """
SELECT c.table_schema, c.table_name, t.table_type, c.column_name, c.data_type,
       CASE WHEN EXISTS (
           SELECT 1 FROM pg_catalog.pg_constraint k
           JOIN pg_catalog.pg_class r ON r.oid=k.conrelid
           JOIN pg_catalog.pg_namespace n ON n.oid=r.relnamespace
           JOIN pg_catalog.pg_attribute a ON a.attrelid=r.oid AND a.attnum=ANY(k.conkey)
           WHERE k.contype='p' AND n.nspname=c.table_schema
             AND r.relname=c.table_name AND a.attname=c.column_name
       ) THEN 'PK' ELSE c.is_nullable END AS nullable_or_key
FROM information_schema.columns c
JOIN information_schema.tables t USING (table_catalog, table_schema, table_name)
WHERE c.table_schema NOT IN ('pg_catalog', 'information_schema')
ORDER BY c.table_schema, c.table_name, c.ordinal_position
"""


def text(value):
    if isinstance(value, bytes):
        return f"<{len(value)} bytes>"
    return "".join(
        char if char.isprintable() else repr(char)[1:-1] for char in str(value)
    )


def quoted(name):
    return '"' + name.replace('"', '""') + '"'


def sqlite_checks(ddl):
    # SQLite exposes CHECK expressions only in the stored CREATE statement.
    tokens = re.compile(
        r"""--[^\n]*|/\*.*?\*/|'(?:''|[^'])*'|"(?:""|[^"])*"|`(?:``|[^`])*`|\[[^\]]*\]|\bCHECK\b|[()]""",
        re.IGNORECASE | re.DOTALL,
    )
    start = None
    depth = 0
    for token in tokens.finditer(ddl):
        value = token.group()
        if start is None:
            if value.upper() == "CHECK":
                start = token.start()
        elif value == "(":
            depth += 1
        elif value == ")":
            depth -= 1
            if depth == 0:
                yield ddl[start : token.end()]
                start = None


def sqlite_structure(db, table):
    schema, name = table
    obj = db.execute(
        "SELECT type,sql FROM sqlite_schema WHERE name=? AND type IN ('table','view')",
        (name,),
    ).fetchone()
    if schema != "main" or not obj:
        raise ValueError("Object not found. Refresh the schema.")
    kind, ddl = obj
    columns = []
    constraints = list(sqlite_checks(ddl)) if kind == "table" else []
    primary = []
    for column, datatype, required, default, pk, hidden in db.execute(
        'SELECT name,type,"notnull",dflt_value,pk,hidden FROM pragma_table_xinfo(?) ORDER BY cid',
        (name,),
    ):
        definition = f"{quoted(column)} {datatype}"
        if required:
            definition += " NOT NULL"
            constraints.append(f"{quoted(column)} NOT NULL")
        if default is not None:
            definition += f" DEFAULT {default}"
        if hidden:
            definition += {
                1: " HIDDEN",
                2: " GENERATED VIRTUAL",
                3: " GENERATED STORED",
            }[hidden]
        if pk:
            primary.append((pk, quoted(column)))
            definition += f" · PK {pk}"
        columns.append(definition)
    if primary:
        constraints.insert(
            0, "PRIMARY KEY (" + ", ".join(col for _, col in sorted(primary)) + ")"
        )
    indexes = []
    for index, origin, sql in db.execute(
        """
        SELECT i.name,i.origin,s.sql FROM pragma_index_list(?) i
        LEFT JOIN sqlite_schema s ON s.type='index' AND s.name=i.name ORDER BY i.name
    """,
        (name,),
    ):
        if sql:
            indexes.append(sql + ";")
        else:
            fields = ", ".join(
                quoted(row[0])
                for row in db.execute(
                    "SELECT name FROM pragma_index_info(?) ORDER BY seqno", (index,)
                )
            )
            clause = ("UNIQUE" if origin == "u" else "PRIMARY KEY") + f" ({fields})"
            indexes.append(f"{quoted(index)} · {clause}")
            if origin == "u":
                constraints.append(clause)
    links = []
    edges = []
    groups = {}
    for source, number, target, local, remote, update, delete in db.execute(
        """
        SELECT s.name,f.id,f."table",f."from",f."to",f.on_update,f.on_delete
        FROM sqlite_schema s JOIN pragma_foreign_key_list(s.name) f
        WHERE s.type='table' AND (s.name=? OR f."table"=? COLLATE NOCASE)
        ORDER BY s.name,f.id,f.seq
    """,
        (name, name),
    ):
        groups.setdefault((source, number, target, update, delete), []).append(
            (local, remote)
        )
    for (source, _, target, update, delete), pairs in groups.items():
        local = ", ".join(quoted(col) for col, _ in pairs)
        remote = ", ".join(quoted(col) for _, col in pairs if col is not None)
        clause = f"FOREIGN KEY ({local}) REFERENCES {quoted(target)}"
        if remote:
            clause += f" ({remote})"
        clause += f" ON UPDATE {update} ON DELETE {delete}"
        if source == name:
            constraints.append(clause)
        other = target if source == name else source
        actual = db.execute(
            "SELECT name FROM sqlite_schema WHERE name=? COLLATE NOCASE AND type='table'",
            (other,),
        ).fetchone()
        if any(remote is None for _, remote in pairs):
            primary = [
                row[0]
                for row in db.execute(
                    "SELECT name FROM pragma_table_info(?) WHERE pk>0 ORDER BY pk",
                    (target,),
                )
            ]
            pairs = [
                (local, primary[index] if index < len(primary) else None)
                for index, (local, _) in enumerate(pairs)
            ]
        edges.append(
            {
                "other": [schema, actual[0] if actual else other],
                "outgoing": source == name,
                "pairs": pairs,
            }
        )
        direction = "Outgoing" if source == name else "Incoming"
        links.append(
            [
                schema,
                actual[0] if actual else other,
                f"{direction} · {quoted(source)} · {clause}",
            ]
        )
    return {
        "kind": kind,
        "ddl": ddl + ";",
        "columns": columns,
        "constraints": constraints,
        "indexes": indexes,
        "links": links,
        "edges": edges,
    }


def postgres_structure(db, table):
    schema, name = table
    db.execute("SET LOCAL search_path = pg_catalog")
    obj = db.execute(
        """
        SELECT c.oid,c.relkind FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        WHERE n.nspname=%s AND c.relname=%s AND c.relkind IN ('r','p','v','f')
        AND (has_table_privilege(c.oid,'SELECT') OR has_any_column_privilege(c.oid,'SELECT'))
    """,
        (schema, name),
    ).fetchone()
    if not obj:
        raise ValueError("Object not found or SELECT privilege missing.")
    oid, kind = obj
    target = f"{quoted(schema)}.{quoted(name)}"
    columns = []
    constraints = []
    required_fields = []
    for column, datatype, required, default, identity, generated in db.execute(
        """
        SELECT a.attname,format_type(a.atttypid,a.atttypmod),a.attnotnull,
               pg_get_expr(d.adbin,d.adrelid),a.attidentity,a.attgenerated
        FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum
        WHERE a.attrelid=%s AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attnum
    """,
        (oid,),
    ):
        definition = f"{quoted(column)} {datatype}"
        if identity:
            policy = "ALWAYS" if identity == "a" else "BY DEFAULT"
            definition += f" GENERATED {policy} AS IDENTITY"
        elif generated:
            storage = "STORED" if generated == "s" else "VIRTUAL"
            definition += f" GENERATED ALWAYS AS ({default}) {storage}"
        elif default is not None:
            definition += f" DEFAULT {default}"
        if required:
            definition += " NOT NULL"
            required_fields.append(f"{quoted(column)} NOT NULL")
        columns.append(definition)
    links = []
    edges = []
    for (
        owner,
        owner_schema,
        owner_name,
        constraint,
        definition,
        remote_schema,
        remote_name,
        pairs,
    ) in db.execute(
        """
        SELECT k.conrelid,n.nspname,c.relname,k.conname,pg_get_constraintdef(k.oid),
               rn.nspname,r.relname,
               (SELECT json_agg(json_build_array(a.attname,b.attname) ORDER BY keys.ord)
                FROM unnest(k.conkey,k.confkey) WITH ORDINALITY AS keys(local_id,remote_id,ord)
                JOIN pg_attribute a ON a.attrelid=k.conrelid AND a.attnum=keys.local_id
                JOIN pg_attribute b ON b.attrelid=k.confrelid AND b.attnum=keys.remote_id)
        FROM pg_constraint k JOIN pg_class c ON c.oid=k.conrelid
        JOIN pg_namespace n ON n.oid=c.relnamespace
        LEFT JOIN pg_class r ON r.oid=k.confrelid
        LEFT JOIN pg_namespace rn ON rn.oid=r.relnamespace
        WHERE (k.conrelid=%s OR k.confrelid=%s) AND k.contype IN ('p','u','f','c','x')
        ORDER BY n.nspname,c.relname,k.conname
    """,
        (oid, oid),
    ):
        clause = f"CONSTRAINT {quoted(constraint)} {definition}"
        if owner == oid:
            constraints.append(clause)
        if remote_name:
            other = (
                (remote_schema, remote_name)
                if owner == oid
                else (owner_schema, owner_name)
            )
            edges.append(
                {"other": other, "outgoing": owner == oid, "pairs": pairs or []}
            )
            direction = "Outgoing" if owner == oid else "Incoming"
            links.append(
                [
                    *other,
                    f"{direction} · {quoted(owner_schema)}.{quoted(owner_name)} · {clause}",
                ]
            )
    indexes = [
        row[0] + ";"
        for row in db.execute(
            "SELECT pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid=%s ORDER BY indexrelid",
            (oid,),
        )
    ]
    if kind == "v":
        ddl = (
            f"CREATE VIEW {target} AS\n"
            + db.execute("SELECT pg_get_viewdef(%s::oid,true)", (oid,)).fetchone()[0]
        )
    else:
        ddl = (
            f"CREATE TABLE {target} (\n  "
            + ",\n  ".join(columns + constraints)
            + "\n);"
        )
    return {
        "kind": {
            "v": "view",
            "p": "partitioned table",
            "f": "foreign table",
            "r": "table",
        }[kind],
        "ddl": ddl,
        "columns": columns,
        "constraints": constraints + required_fields,
        "indexes": indexes,
        "links": links,
        "edges": edges,
    }


def metadata(db, table, *, postgres):
    if not table:
        return []
    schema, name = table
    if postgres:
        return db.execute(
            """
            SELECT a.attname, EXISTS (
                SELECT 1 FROM pg_constraint k WHERE k.conrelid=c.oid
                AND k.contype='p' AND a.attnum=ANY(k.conkey)
            ), a.attgenerated <> '' OR a.attidentity='a'
            FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            JOIN pg_attribute a ON a.attrelid=c.oid
            WHERE n.nspname=%s AND c.relname=%s AND c.relkind IN ('r','p')
            AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attnum
        """,
            (schema, name),
        ).fetchall()
    if (
        schema != "main"
        or not db.execute(
            "SELECT 1 FROM sqlite_schema WHERE name=? AND type='table'", (name,)
        ).fetchone()
    ):
        return []
    return db.execute(
        "SELECT name,pk,hidden FROM pragma_table_xinfo(?) WHERE hidden<>1 ORDER BY cid",
        (name,),
    ).fetchall()


def fingerprint(row, fields):
    return hashlib.sha256(repr((fields, tuple(row))).encode()).hexdigest()


def edit_batch(db, table, changes, *, postgres, preview=False):
    fields = metadata(db, table, postgres=postgres)
    if isinstance(changes, dict):
        changes = [changes]
    if not changes:
        raise ValueError("Empty batch.")
    statements = []
    for number, change in enumerate(changes, 1):
        try:
            sql, params = edit_statement(
                db, table, change, fields, postgres=postgres, preview=preview
            )
            if preview:
                statements.append(
                    f"{number}. {sql}\n{json.dumps(params, ensure_ascii=False)}"
                )
            elif db.execute(sql, params).rowcount != 1:
                raise ValueError("Expected exactly one affected row.")
        except Exception as error:
            raise ValueError(f"Operation {number}: {error}") from error
    return {"preview": statements} if preview else {"changed": len(changes)}


def edit_statement(db, table, change, fields, *, postgres, preview):
    keys = [name for name, pk, _ in fields if pk]
    if not keys:
        raise ValueError("Editing requires a table with a primary key.")

    def identifier(name):
        if postgres:
            name = name.replace("%", "%%")
        return '"' + name.replace('"', '""') + '"'

    target = ".".join(map(identifier, table))
    marker = "%s" if postgres else "?"
    action = change["action"]
    values = change["values"]
    allowed = {
        name
        for name, pk, generated in fields
        if not generated and (not pk or action == "insert")
    }
    if not values.keys() <= allowed:
        raise ValueError("Column is read-only or schema has changed.")
    params = list(values.values())
    if action == "insert":
        if values:
            columns = ",".join(map(identifier, values))
            placeholders = ",".join([marker] * len(values))
            sql = f"INSERT INTO {target} ({columns}) VALUES ({placeholders})"
        else:
            sql = f"INSERT INTO {target} DEFAULT VALUES"
    else:
        identity = change["identity"]
        if set(identity) != set(keys) or None in identity.values():
            raise ValueError("Invalid row key.")
        predicate = " AND ".join(f"{identifier(name)}={marker}" for name in keys)
        key_values = [identity[name] for name in keys]
        if not preview:
            lock = " FOR UPDATE" if postgres else ""
            rows = db.execute(
                f"SELECT * FROM {target} WHERE {predicate}{lock}", key_values
            ).fetchmany(2)
            if len(rows) != 1 or fingerprint(rows[0], fields) != change["version"]:
                raise ValueError(
                    "Row changed or disappeared. Discard edits and reload the table."
                )
        params.extend(key_values)
        if action == "delete" and not values:
            sql = f"DELETE FROM {target} WHERE {predicate}"
        elif action == "update" and values:
            assignments = ",".join(f"{identifier(name)}={marker}" for name in values)
            sql = f"UPDATE {target} SET {assignments} WHERE {predicate}"
        else:
            raise ValueError("No changes to apply.")
    return sql, params


def result(cursor, limit, fields=()):
    if cursor.description is None:
        return {"changed": cursor.rowcount}
    columns = [column[0] for column in cursor.description]
    rows = cursor.fetchmany(limit + 1)
    values = []
    for row in rows[:limit]:
        cells = []
        for value in row:
            if value is None:
                cells.append(None)
            else:
                value = text(value)
                cells.append(value if len(value) <= 1024 else value[:1023] + "…")
        values.append(cells)
    data = {"columns": columns, "rows": values, "truncated": len(rows) > limit}
    keys = [name for name, pk, _ in fields if pk]
    if keys and len(fields) == len(columns):
        data["columns"] = [name for name, _, _ in fields]
        data["keys"] = keys
        data["generated"] = [name for name, _, generated in fields if generated]
        data["versions"] = [fingerprint(row, fields) for row in rows[:limit]]
        data["protected"] = [
            [
                name
                for (name, _, _), value in zip(fields, row, strict=True)
                if isinstance(value, bytes)
                or len(str(value)) > 1024
                or not str(value).isprintable()
            ]
            for row in rows[:limit]
        ]
    return data


def page_query(query, page, *, postgres):
    offset = page["offset"]
    width = page["width"]
    sort = page.get("sort")
    needle = page.get("filter", "")
    if (
        type(offset) is not int
        or offset < 0
        or offset % LIMIT
        or type(width) is not int
        or not 1 <= width <= 2000
        or (sort is not None and (type(sort) is not int or not 0 <= sort < width))
    ):
        raise ValueError("Invalid result page or column.")
    # Positional aliases also handle duplicate column labels and computed expressions.
    names = [f"field_{index}" for index in range(width)]
    sql = f"WITH ferron_rows({','.join(names)}) AS (\n{query}\n) SELECT ferron_rows.* FROM ferron_rows"
    params = ()
    if needle:
        if postgres:
            sql = sql.replace("%", "%%")
        marker = "%s" if postgres else "?"
        sql += f" CROSS JOIN (SELECT lower({marker}) AS needle) AS search WHERE "
        function = "strpos" if postgres else "instr"
        sql += " OR ".join(
            f"{function}(lower(CAST({name} AS TEXT)),search.needle)>0" for name in names
        )
        params = (needle,)
    if sort is not None:
        direction = "DESC" if page.get("descending") else "ASC"
        tie = "CAST(ferron_rows AS TEXT)" if postgres else ",".join(names)
        sql += f" ORDER BY {names[sort]} {direction}, {tie}"
    return f"{sql} LIMIT {LIMIT + 1} OFFSET {offset}", params


def sqlite(target, mode, query, confirm, finish, limit, page, table, change):
    path = Path(target).expanduser().resolve()
    write = mode in ("write", "edit")
    uri = path.as_uri() + ("?mode=rw" if write else "?mode=ro")
    with closing(sqlite3.connect(uri, uri=True, timeout=3, isolation_level=None)) as db:
        db.execute("PRAGMA trusted_schema = OFF")
        db.execute("PRAGMA foreign_keys = ON")
        allowed = {
            sqlite3.SQLITE_SELECT,
            sqlite3.SQLITE_READ,
            sqlite3.SQLITE_FUNCTION,
            sqlite3.SQLITE_RECURSIVE,
        }
        changes = {sqlite3.SQLITE_INSERT, sqlite3.SQLITE_UPDATE, sqlite3.SQLITE_DELETE}
        modifies = False

        def authorize(action, *_):
            nonlocal modifies
            if write and action in changes:
                modifies = True
                return sqlite3.SQLITE_OK
            return sqlite3.SQLITE_OK if action in allowed else sqlite3.SQLITE_DENY

        if write:
            confirm(str(path), query)
            db.execute("BEGIN IMMEDIATE" if change else "BEGIN")
        else:
            db.execute("PRAGMA query_only = ON")
        deadline = time.monotonic() + 10
        db.set_progress_handler(lambda: time.monotonic() > deadline, 10000)
        if mode == "structure":
            return {"structure": sqlite_structure(db, table)}
        if mode == "preview":
            return edit_batch(db, table, change, postgres=False, preview=True)
        if mode == "edit":
            data = edit_batch(db, table, change, postgres=False)
            if finish(data):
                db.commit()
            else:
                db.rollback()
            return data
        fields = metadata(db, table, postgres=False)
        if mode != "schema":
            db.set_authorizer(authorize)
        params = ()
        if page:
            # sqlite3.complete_statement ignores semicolons inside strings and comments.
            for index, char in enumerate(query):
                if char == ";" and sqlite3.complete_statement(query[: index + 1]):
                    query = query[:index] + query[index + 1 :]
                    break
            query, params = page_query(query, page, postgres=False)
        cursor = db.execute(SQLITE_SCHEMA if mode == "schema" else query, params)
        if write and not modifies:
            raise ValueError("Expected INSERT, UPDATE or DELETE.")
        data = result(cursor, limit, fields)
        cursor.close()
        if write:
            db.set_authorizer(None)
            data["changed"] = db.total_changes
            if finish(data):
                db.commit()
            else:
                db.rollback()
        return data


def postgres(target, mode, query, confirm, finish, limit, page, table, change):
    import psycopg
    from pglast import ast, parse_sql

    if not target:
        raise ValueError("Specify a PostgreSQL service from ~/.pg_service.conf.")
    write = mode in ("write", "edit")
    if mode == "schema":
        query = POSTGRES_SCHEMA
    if mode not in ("edit", "preview", "structure"):
        statements = parse_sql(query)
        if len(statements) != 1:
            raise ValueError("Select exactly one statement.")
        statement = statements[0].stmt
        if write:
            if not isinstance(
                statement, (ast.InsertStmt, ast.UpdateStmt, ast.DeleteStmt)
            ):
                raise ValueError(
                    "Only INSERT, UPDATE and DELETE are supported for writes."
                )
            if statement.returningClause:
                raise ValueError("Use a separate SELECT instead of RETURNING.")
        elif not isinstance(statement, ast.SelectStmt) or statement.intoClause:
            raise ValueError("Read mode requires a SELECT.")
    with psycopg.connect(service=target, connect_timeout=5) as db:
        db.read_only = not write
        address = f"{db.info.user}@{db.info.host}:{db.info.port}/{db.info.dbname}"
        if write:
            confirm(address, query)
        db.execute("SET LOCAL statement_timeout = '10s'")
        db.execute("SET LOCAL lock_timeout = '3s'")
        if mode == "structure":
            return {"structure": postgres_structure(db, table)}
        if mode == "preview":
            return edit_batch(db, table, change, postgres=True, preview=True)
        if write:
            data = (
                edit_batch(db, table, change, postgres=True)
                if mode == "edit"
                else result(db.execute(query, prepare=True), limit)
            )
            if not finish(data):
                db.rollback()
        else:
            with db.cursor(name="ferron_read") as cursor:
                if page:
                    length = statements[0].stmt_len
                    if length:
                        query = query[:length]
                    query, params = page_query(query, page, postgres=True)
                    cursor.execute(query, params or None)
                else:
                    cursor.execute(query)
                data = result(cursor, limit, metadata(db, table, postgres=True))
            db.rollback()
        return dict(data, address=address)


def run(
    engine,
    target,
    mode,
    query,
    confirm,
    finish,
    *,
    schema_limit=LIMIT,
    page=None,
    table=None,
    change=None,
):
    if mode not in ("read", "schema", "write", "edit", "preview", "structure"):
        raise ValueError("Unknown operation")
    if mode not in ("schema", "edit", "preview", "structure") and (
        not query.strip() or "\0" in query
    ):
        raise ValueError("Empty query or embedded NUL.")
    limit = schema_limit if mode == "schema" else LIMIT
    return {"sqlite": sqlite, "postgres": postgres}[engine](
        target,
        mode,
        query,
        confirm,
        finish,
        limit,
        page if mode == "read" else None,
        table,
        change,
    )


def panel():
    def reply(data):
        print(json.dumps(data, allow_nan=False), flush=True)

    def confirm(address, query):
        if request.get("confirmed") is not True:
            raise ValueError("Write requires confirmation.")

    def finish(data):
        nonlocal committed
        reply(dict(data, pending=True))
        committed = sys.stdin.readline() == "commit\n"
        return committed

    committed = False
    try:
        request = json.loads(sys.stdin.readline())
        data = run(
            request["engine"],
            request["target"],
            request["mode"],
            request["query"],
            confirm,
            finish,
            schema_limit=SCHEMA_LIMIT,
            page=request.get("page"),
            table=request.get("table"),
            change=request.get("change"),
        )
        if request["mode"] in ("write", "edit"):
            data = {"message": "Committed" if committed else "Rolled back"}
        reply(data)
    except Exception as error:  # noqa: BLE001 - optional driver errors cross the JSON boundary.
        reply({"error": text(error)})


if __name__ == "__main__":
    panel()
