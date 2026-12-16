"""Only run via f5-sql.sh, against the disposable fixtures it creates."""

import importlib
import io
import json
import os
import subprocess
import sys
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

if not (Path.cwd().name.startswith("ferron-sql.") and Path("demo.sqlite3").is_file()):
    sys.exit("Run the isolated project with f5-sql.sh.")

sys.path.insert(0, str(Path.cwd() / ".zed"))
sql = importlib.import_module("ferron_sql")

ERRORS = (ValueError, sql.sqlite3.Error, sql.psycopg.Error, sql.ParseError)


class SQLTests(unittest.TestCase):
    def execute(self, engine, query, mode="read", answer=""):
        output = io.StringIO()
        with (
            patch.dict(os.environ, ZED_SELECTED_TEXT=query, ZED_FILE="query.sql"),
            patch.object(sys.stdin, "isatty", return_value=True),
            patch("builtins.input", return_value=answer),
            redirect_stdout(output),
        ):
            sql.execute(
                engine, mode, None if mode == "schema" else sql.editor_sql(mode)
            )
        return output.getvalue()

    def check_panel(self, engine, series):
        target = (
            str(Path("demo.sqlite3").resolve()) if engine == "sqlite" else "ferron_test"
        )

        def request(
            mode,
            query,
            decision="",
            confirmed=False,
            page=None,
            table=None,
            change=None,
        ):
            payload = {
                "engine": engine,
                "target": target,
                "mode": mode,
                "query": query,
                "confirmed": confirmed,
                "page": page,
                "table": table,
                "change": change,
            }
            output = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    "-u",
                    "-X",
                    "utf8",
                    "-c",
                    Path(".zed/ferron_database.py").read_text(),
                ],
                input=json.dumps(payload) + "\n" + decision,
                text=True,
                capture_output=True,
                check=True,
                timeout=20,
            )
            return [json.loads(line) for line in output.stdout.splitlines()]

        schema_rows = request("schema", "")[0]["rows"]
        self.assertIn("products", [row[1] for row in schema_rows])
        self.assertEqual(
            [
                row[3]
                for row in schema_rows
                if row[1] == "variants" and row[5] in ("PK", "1", "2")
            ],
            ["product", "variant"],
        )
        read = "SELECT price FROM products WHERE id=3"
        page = request("read", series)[0]
        self.assertTrue(page["truncated"])
        self.assertEqual(len(page["rows"]), 100)
        self.assertEqual(
            request("read", "SELECT NULL, 'NULL', 'Привет'")[0]["rows"],
            [[None, "NULL", "Привет"]],
        )

        table = ["main" if engine == "sqlite" else "public", "products"]

        def structure(name):
            response = request("structure", "", table=[table[0], name])[0]
            self.assertIn("structure", response, response)
            return response["structure"]

        stock = structure("stock")
        self.assertIn("CHECK", stock["ddl"])
        self.assertIn("CHECK", " ".join(stock["constraints"]))
        pairs = [["product", "product"], ["variant", "variant"]]
        self.assertEqual(
            stock["edges"],
            [{"other": [table[0], "variants"], "outgoing": True, "pairs": pairs}],
        )
        self.assertEqual(structure("product_view")["edges"], [])
        self.assertEqual(
            structure("tree_nodes")["edges"],
            [
                {
                    "other": [table[0], "tree_nodes"],
                    "outgoing": True,
                    "pairs": [["parent_id", "id"]],
                }
            ],
        )
        self.assertIn("Outgoing", stock["links"][0][2])
        self.assertIn("NOT NULL", " ".join(structure("products")["constraints"]))
        self.assertIn("UNIQUE", " ".join(stock["constraints"]))
        self.assertIn("stock_available", " ".join(stock["indexes"]))
        self.assertIn("WHERE", " ".join(stock["indexes"]))
        self.assertEqual(len(stock["links"]), 1)
        self.assertEqual(stock["links"][0][:2], [table[0], "variants"])
        self.assertIn("ON DELETE CASCADE", stock["links"][0][2])
        parent = structure("variants")
        self.assertEqual(parent["links"][0][1], "stock")
        self.assertEqual(
            parent["edges"],
            [{"other": [table[0], "stock"], "outgoing": False, "pairs": pairs}],
        )
        self.assertIn("Incoming", parent["links"][0][2])
        self.assertIn("PRIMARY KEY", " ".join(parent["constraints"]))
        self.assertIn("GENERATED", " ".join(parent["columns"]))
        self.assertIn("CREATE VIEW", structure("product_view")["ddl"])
        self.assertIn("error", request("structure", "", table=[table[0], "missing"])[0])

        def preview():
            return request("read", "SELECT * FROM products WHERE id=99", table=table)[0]

        def edit(action, values, version=None, decision="commit", confirmed=True):
            change = {
                "action": action,
                "values": values,
                "identity": {"id": "99"},
                "version": version,
            }
            return request(
                "edit", "", decision + "\n", confirmed, table=table, change=change
            )

        values = {"id": "99", "name": "O'Reilly %", "price": "42"}
        self.assertIn("error", edit("insert", values, confirmed=False)[0])
        self.assertEqual(edit("insert", values)[1]["message"], "Committed")
        record = preview()
        self.assertEqual(record["keys"], ["id"])
        self.assertEqual(record["rows"], [["99", "O'Reilly %", "42"]])
        version = record["versions"][0]
        self.assertIn("error", edit("update", {"id": "100"}, version)[0])
        self.assertIn("error", edit("update", {"name": None}, version)[0])
        self.assertEqual(
            edit("update", {"price": "45"}, version, "rollback")[1]["message"],
            "Rolled back",
        )
        self.assertEqual(preview()["rows"], record["rows"])
        self.assertEqual(
            edit("update", {"price": "45", "name": "Чай"}, version)[0]["changed"], 1
        )
        self.assertIn("error", edit("delete", {}, version)[0])
        self.assertEqual(preview()["rows"], [["99", "Чай", "45"]])
        self.assertEqual(
            edit("delete", {}, preview()["versions"][0])[1]["message"], "Committed"
        )
        self.assertEqual(preview()["rows"], [])

        def records():
            return request(
                "read", "SELECT * FROM products WHERE id>=90 ORDER BY id", table=table
            )[0]

        def batch(changes, decision="commit"):
            return request(
                "edit", "", decision + "\n", True, table=table, change=changes
            )

        inserts = [
            {"action": "insert", "values": dict(values, id=str(number))}
            for number in [90, 91, 92]
        ]
        self.assertIn("Operation 2", batch([inserts[0], inserts[0]])[0]["error"])
        self.assertEqual(records()["rows"], [])
        self.assertEqual(batch(inserts)[0]["changed"], 3)
        before = records()

        def operation(index, action, fields):
            return {
                "action": action,
                "identity": {"id": before["rows"][index][0]},
                "values": fields,
                "version": before["versions"][index],
            }

        mixed = [
            operation(0, "update", {"name": "Tea 'green'"}),
            operation(1, "delete", {}),
            {"action": "insert", "values": values},
        ]
        plan = request("preview", "", table=table, change=mixed)[0]["preview"]
        self.assertEqual(len(plan), 3)
        for statement, verb in zip(plan, ["UPDATE", "DELETE", "INSERT"], strict=True):
            self.assertIn(verb, statement)
        self.assertNotIn("green", plan[0].splitlines()[0])
        self.assertEqual(records(), before)
        self.assertIn(
            "Operation 2",
            batch([mixed[0], dict(mixed[1], version="stale")])[0]["error"],
        )
        self.assertEqual(records(), before)
        self.assertEqual(batch(mixed, "rollback")[1]["message"], "Rolled back")
        self.assertEqual(records(), before)
        self.assertEqual(batch(mixed)[1]["message"], "Committed")
        self.assertEqual(
            records()["rows"],
            [
                ["90", "Tea 'green'", "42"],
                ["92", "O'Reilly %", "42"],
                ["99", "O'Reilly %", "42"],
            ],
        )
        before = records()
        self.assertEqual(
            batch([operation(index, "delete", {}) for index in range(3)])[0]["changed"],
            3,
        )

        for name in ("notes", "product_view"):
            readonly = [table[0], name]
            self.assertNotIn(
                "keys", request("read", f"SELECT * FROM {name}", table=readonly)[0]
            )
            self.assertIn(
                "error",
                request(
                    "edit",
                    "",
                    confirmed=True,
                    table=readonly,
                    change={"action": "insert", "values": {}},
                )[0],
            )
        variants = [table[0], "variants"]

        def modify(action, values, identity=None, version=None):
            return request(
                "edit",
                "",
                "commit\n",
                True,
                table=variants,
                change={
                    "action": action,
                    "identity": identity,
                    "version": version,
                    "values": values,
                },
            )

        query = "SELECT * FROM variants ORDER BY variant"
        for variant in ["1", "2"]:
            self.assertEqual(
                modify("insert", {"product": "1", "variant": variant})[1]["message"],
                "Committed",
            )
        record = request(
            "read",
            query,
            table=variants,
            page={"offset": 0, "width": 4, "sort": 1, "descending": True},
        )[0]
        self.assertEqual(record["keys"], ["product", "variant"])
        self.assertEqual(record["generated"], ["total"])
        self.assertEqual(record["rows"][0], ["1", "2", "new", "3"])
        key = {"product": "1", "variant": "2"}
        version = record["versions"][0]
        self.assertIn("error", modify("update", {"total": "5"}, key, version)[0])
        self.assertIn("error", modify("delete", {}, {"product": "1"}, version)[0])
        self.assertEqual(
            modify("update", {"label%": None}, key, version)[1]["message"], "Committed"
        )
        self.assertEqual(
            request("read", query, table=variants)[0]["rows"],
            [["1", "1", "new", "2"], ["1", "2", None, "3"]],
        )

        def fetch(query, **options):
            return request("read", query, page={"width": 1, "offset": 0, **options})[0]

        last = fetch(series, offset=100, sort=0)
        self.assertEqual(len(last["rows"]), 20)
        self.assertFalse(last["truncated"])
        self.assertEqual(fetch(series, sort=0, descending=True)["rows"][0], ["120"])
        self.assertIn(["120"], fetch(series, filter="120")["rows"])
        combined = f"WITH numbers(n) AS ({series.strip().rstrip(';')}) SELECT n, 'Item' AS label FROM numbers ORDER BY n LIMIT 115;"
        options = {"width": 2, "filter": "item", "sort": 0, "descending": True}
        self.assertEqual(fetch(combined, **options)["rows"][0], ["115", "Item"])
        self.assertEqual(
            fetch(combined, offset=100, **options)["rows"],
            [[str(number), "Item"] for number in range(15, 0, -1)],
        )
        self.assertEqual(
            fetch(combined, width=2, offset=100)["rows"][0], ["101", "Item"]
        )
        literal = "SELECT 'Привет;%_' AS x, NULL AS x; -- comment"
        self.assertEqual(
            fetch(literal, width=2, filter="%_")["rows"], [["Привет;%_", None]]
        )
        self.assertEqual(fetch(literal, width=2, filter="' OR true --")["rows"], [])
        self.assertIn("error", fetch(series, sort=2))
        self.assertIn("error", fetch(series, offset=-100))
        initial = request("read", read)
        update = "UPDATE products SET price=price+1 WHERE id=3"
        self.assertIn("error", request("write", update)[0])
        self.assertIn("error", request("read", update)[0])
        for decision in ["rollback\n", ""]:
            pending, final = request("write", update, decision, True)
            self.assertTrue(pending["pending"])
            self.assertEqual(pending["changed"], 1)
            self.assertEqual(final["message"], "Rolled back")
            self.assertEqual(request("read", read), initial)
        self.assertEqual(
            request("write", update, "commit\n", True)[1]["message"], "Committed"
        )
        self.assertNotEqual(request("read", read), initial)
        request("write", update.replace("+1", "-1"), "commit\n", True)
        self.assertEqual(request("read", read), initial)

    def check_database(self, engine, series):
        self.check_panel(engine, series)
        read = "SELECT price FROM products WHERE id=3"
        update = Path("update.sql").read_text()
        self.assertIn("Coffee", self.execute(engine, ""))
        self.assertNotIn("Coffee", self.execute(engine, read))
        self.assertIn("products", self.execute(engine, "", "schema"))
        self.assertIn("100 rows (truncated)", self.execute(engine, series))
        self.assertIn("NULL", self.execute(engine, "SELECT NULL AS empty"))
        for query in [
            update,
            "DELETE FROM products",
            "SELECT 1; SELECT 2",
            "DROP TABLE products",
        ]:
            with self.assertRaises(ERRORS):
                self.execute(engine, query)
        with self.assertRaises(ValueError):
            self.execute(engine, "", "write", "APPLY")
        with self.assertRaises(ERRORS):
            self.execute(engine, "DROP TABLE products", "write", "APPLY")
        with self.assertRaisesRegex(ValueError, "Cancelled"):
            self.execute(engine, update, "write", "no")
        with self.assertRaises(ERRORS):
            self.execute(engine, update + " DELETE FROM products;", "write", "APPLY")
        self.assertIn("\n9 ", self.execute(engine, read))
        self.assertIn("Committed.", self.execute(engine, update, "write", "APPLY"))
        self.assertIn("\n10 ", self.execute(engine, read))
        self.execute(engine, "UPDATE products SET price=9 WHERE id=3", "write", "APPLY")

    def test_sqlite_checks(self):
        checks = importlib.import_module("ferron_database").sqlite_checks
        ddl = """CREATE TABLE t ("check" TEXT DEFAULT 'CHECK(fake)', /* CHECK(false) */
               val INT CHECK (abs(val) > 0), CHECK (instr("check", ')') = 0))"""
        self.assertEqual(
            list(checks(ddl)),
            ["CHECK (abs(val) > 0)", """CHECK (instr("check", ')') = 0)"""],
        )

    def test_sqlite(self):
        self.check_database(
            "sqlite",
            """
            WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<120)
            SELECT n FROM seq
        """,
        )
        for query in ["ATTACH 'extra.db' AS extra", "PRAGMA query_only=OFF", "BEGIN"]:
            with self.assertRaises(sql.sqlite3.Error):
                self.execute("sqlite", query)
        self.assertFalse(Path("extra.db").exists())
        with (
            patch.dict(os.environ, FERRON_SQLITE="missing.sqlite3"),
            self.assertRaises(sql.sqlite3.OperationalError),
        ):
            self.execute("sqlite", "SELECT 1")
        self.assertFalse(Path("missing.sqlite3").exists())

    @unittest.skipUnless(os.getenv("PGSERVICE") == "ferron_test", "use --postgres")
    def test_postgres(self):
        self.check_database("postgres", "SELECT generate_series(1,120)")
        self.assertIn(
            "on",
            self.execute(
                "postgres", "SELECT current_setting('transaction_read_only') AS mode"
            ),
        )
        with self.assertRaises(sql.psycopg.errors.FeatureNotSupported):
            self.execute(
                "postgres",
                "WITH d AS (DELETE FROM products RETURNING *) SELECT * FROM d",
            )


if __name__ == "__main__":
    unittest.main()
