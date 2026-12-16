"""SQL tasks for Ferron. The editor passes SQL through the environment, never the shell."""

import argparse
import os
import sqlite3
import sys
from pathlib import Path

import psycopg
import sqlparse
from ferron_database import run, text
from pglast.parser import ParseError
from sqlparse.exceptions import SQLParseError


def show(data):
    if "columns" not in data:
        print(f"Changed rows: {data['changed']}")
        return
    table = [[text(name) for name in data["columns"]]]
    table.extend(
        ["NULL" if value is None else value for value in row] for row in data["rows"]
    )
    widths = [min(48, max(map(len, column))) for column in zip(*table)]
    for index, row in enumerate(table):
        print(
            " | ".join(
                value.ljust(width) if len(value) <= width else value[: width - 1] + "…"
                for value, width in zip(row, widths)
            )
        )
        if index == 0:
            print("-+-".join("-" * width for width in widths))
    print(f"{len(table) - 1} rows" + (" (truncated)" if data["truncated"] else ""))


def editor_sql(mode):
    selected = os.getenv("ZED_SELECTED_TEXT", "")
    if selected.strip():
        return selected
    if mode == "write":
        raise ValueError("Select exactly one INSERT, UPDATE or DELETE before writing.")
    path = Path(os.getenv("ZED_FILE", ""))
    if path.suffix.lower() != ".sql":
        raise ValueError("Open a saved .sql file or select a query.")
    return path.read_text(encoding="utf-8-sig")


def confirm(target, query):
    print(f"Write to {text(target)}")
    for line in query.splitlines():
        print("  " + text(line))
    if not sys.stdin.isatty() or input("Type APPLY to execute: ") != "APPLY":
        raise ValueError("Cancelled. No changes made.")


def execute(engine, mode, query):
    target = (
        os.environ.get("FERRON_SQLITE", "demo.sqlite3")
        if engine == "sqlite"
        else os.getenv("PGSERVICE")
    )
    data = run(engine, target, mode, query, confirm, lambda _: True)
    print(f"{engine} | {text(data.get('address', target))} | {mode}")
    show(data)
    if mode == "write":
        print("Committed.")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("engine", choices=["sqlite", "postgres", "format"])
    parser.add_argument(
        "mode", nargs="?", choices=["read", "write", "schema"], default="read"
    )
    args = parser.parse_args()
    if args.engine == "format":
        source = sys.stdin.read()
        formatted = sqlparse.format(source, reindent=True, keyword_case="upper")
        sys.stdout.write(formatted.rstrip() + "\n" if formatted.strip() else source)
        return
    query = None if args.mode == "schema" else editor_sql(args.mode)
    execute(args.engine, args.mode, query)


if __name__ == "__main__":
    try:
        main()
    except (
        OSError,
        EOFError,
        ValueError,
        sqlite3.Error,
        psycopg.Error,
        ParseError,
        SQLParseError,
    ) as error:
        sys.exit("SQL: " + text(error))
