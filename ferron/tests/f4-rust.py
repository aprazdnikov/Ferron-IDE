"""Run through ./ferron/tests/f4-rust.sh in the disposable desktop."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import messages, quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.5)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def choose(shortcut, label):
    xdo("key", shortcut)
    time.sleep(0.5)
    xdo("type", label)
    capture("picker")
    xdo("key", "Return")


def main():
    home = Path(tempfile.mkdtemp())
    tools = home / "bin"
    tools.mkdir()
    os.environ.update(
        HOME=str(home),
        SHELL="/bin/bash",
        PATH=f"{tools}:/rust/bin:" + os.environ["PATH"],
    )
    project = Path(
        subprocess.check_output(
            ["ferron/tests/fer-06.sh", "--f4"], text=True
        ).splitlines()[-1]
    )
    source = project / "app/src/main.rs"
    library = project / "math/src/lib.rs"
    for name, binary in [
        ("gdb", "/usr/bin/gdb"),
        ("rust-analyzer", "/rust/bin/rust-analyzer"),
    ]:
        wrapper = tools / name
        wrapper.write_text(f"""#!/bin/bash
set -o pipefail
echo "$RUSTUP_TOOLCHAIN" > "$HOME/{name}-$$.sdk"
tee "$HOME/{name}-$$.in" | {binary} "$@" | tee "$HOME/{name}-$$.out"
""")
        wrapper.chmod(0o755)
    cargo = tools / "cargo"
    cargo.write_text("""#!/bin/bash
log="$HOME/cargo-$$"
echo "$*" > "$log.args"
echo "$RUSTUP_TOOLCHAIN" > "$log.sdk"
/rust/bin/cargo "$@" > >(tee "$log.stdout") 2> >(tee "$log.stderr" >&2)
result=$?
wait
echo "$result" > "$log.exit"
exit "$result"
""")
    cargo.chmod(0o755)
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "base_keymap": "JetBrains",
                "ui_language": "en-US",
                "theme": "Ferron Studio Dark",
                "auto_update": False,
                "format_on_save": "off",
                "lsp": {
                    "rust-analyzer": {"binary": {"path": str(tools / "rust-analyzer")}}
                },
                "session": {"trust_all_worktrees": True},
            }
        )
    )

    check_sdk = os.environ.get("FER_CHECK_SDK") == "1"
    if check_sdk:
        (project / "package.json").write_text('{"name":"mixed","private":true}')
        (project / "web").mkdir()
        (project / "web/index.js").write_text("export const value = 42;")
        (config / "keymap.json").write_text(
            json.dumps([{"bindings": {"ctrl-alt-u": "ferron::ManageSdks"}}])
        )

    def switch_sdk(name):
        sdk = home / name
        (sdk / "bin").mkdir(parents=True)
        (sdk / "bin/rustc").symlink_to("/rust/bin/rustc")
        (sdk / "bin/cargo").symlink_to(cargo)
        xdo("key", "ctrl+alt+u")
        time.sleep(1)
        for x, y in [(333, 258), (606, 580)]:
            xdo("mousemove", str(x), str(y), "click", "1")
            time.sleep(0.6)
        xdo("key", "ctrl+a")
        xdo("type", str(sdk))
        xdo("mousemove", "1086", "654", "click", "1")
        time.sleep(1)
        xdo("key", "Escape")

        def switched():
            return any(
                file.read_text().strip() == str(sdk)
                and any(
                    message.get("method") == "textDocument/didOpen"
                    for message in messages(file.with_suffix(".in"))
                )
                for file in home.glob("rust-analyzer-*.sdk")
                if file.with_suffix(".in").is_file()
            )

        wait_for(switched, "rust-analyzer SDK " + name, 20)
        print("LSP SDK", name, flush=True)
        return sdk

    def trace(name, suffix):
        for file in home.glob(f"{name}-*.{suffix}"):
            yield from messages(file)

    def task(label, args, code, expected):
        seen = set(home.glob("cargo-*.args"))
        choose("alt+shift+76", "Cargo: " + label)
        invocation = wait_for(
            lambda: next(
                (
                    file
                    for file in set(home.glob("cargo-*.args")) - seen
                    if file.read_text().strip() == args
                ),
                None,
            ),
            label,
            20,
        )
        if check_sdk:
            assert invocation.with_suffix(".sdk").read_text().strip() == str(second_sdk)
        result = invocation.with_suffix(".exit")
        wait_for(lambda: result.exists() and result.read_text().strip(), label)
        output = (
            invocation.with_suffix(".stdout").read_text()
            + invocation.with_suffix(".stderr").read_text()
        )
        assert int(result.read_text()) == code and expected in output, output
        if args == "run -p app":
            assert invocation.with_suffix(".stdout").read_text().strip() == expected, (
                output
            )
        print(label, code, expected, flush=True)
        time.sleep(0.5)

    def debugger(label, frame, line):
        seen = set(home.glob("gdb-*.out"))
        choose("shift+75", "Rust: " + label + " (GDB)")
        session = wait_for(
            lambda: next(iter(set(home.glob("gdb-*.out")) - seen), None),
            "GDB start",
            25,
        )
        wait_for(
            lambda: any(
                m.get("event") == "stopped" and m["body"]["reason"] == "breakpoint"
                for m in messages(session)
            ),
            label + " breakpoint",
        )
        wait_for(
            lambda: any(
                f["name"] == frame and f["line"] == line
                for m in messages(session)
                for f in m.get("body", {}).get("stackFrames", [])
            ),
            frame,
        )
        capture("stopped")
        print("Breakpoint", frame, line, flush=True)
        return session

    def resume(session, code=0):
        xdo("key", "75")
        wait_for(
            lambda: any(
                m.get("event") == "exited" and m["body"]["exitCode"] == code
                for m in messages(session)
            ),
            f"GDB exit {code}",
        )
        time.sleep(0.8)

    def edit_expected(before, after):
        xdo(
            "key",
            "ctrl+Home",
            *(["Down"] * 6),
            "End",
            "Left",
            "Left",
            "BackSpace",
            "BackSpace",
        )
        xdo("type", after)
        xdo("key", "ctrl+s")
        wait_for(
            lambda: f"double(21), {after});" in library.read_text(),
            f"change {before} to {after}",
        )

    def focus_workspace():
        window = (
            wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "ferron-06", check=False
                ),
                "workspace",
            )
            .splitlines()[0]
            .decode()
        )
        xdo("windowfocus", window)
        return window

    process = subprocess.Popen(["target/debug/ferron", project, source])
    try:
        window = focus_workspace()
        wait_for(
            lambda: any(
                m.get("method") == "textDocument/didOpen"
                for m in trace("rust-analyzer", "in")
            ),
            "rust-analyzer",
            30,
        )
        if check_sdk:
            first_sdk = switch_sdk("first")
        # didOpen can precede indexing dependencies in another workspace member.
        for attempt in range(10):
            time.sleep(2)
            if b"lib.rs" in xdo("getwindowname", window):
                break
            xdo("key", "ctrl+Home", "Down", "End", *(["Left"] * 8), "ctrl+b")
        capture("definition")
        wait_for(
            lambda: b"lib.rs" in xdo("getwindowname", window),
            "rust-analyzer definition",
        )
        print("Cross-package definition PASS", flush=True)
        xdo("key", "ctrl+alt+Left")
        wait_for(lambda: b"main.rs" in xdo("getwindowname", window), "navigation back")
        time.sleep(0.5)
        xdo("key", "ctrl+Home", "Down", "ctrl+74")
        capture("breakpoint")
        session = debugger("app", "app::main", 2)
        if check_sdk:
            assert session.with_suffix(".sdk").read_text().strip() == str(first_sdk)
            second_sdk = switch_sdk("second")
            assert not any(m.get("event") == "exited" for m in messages(session))
        xdo("key", "73")
        wait_for(
            lambda: any(
                [f["name"] for f in m.get("body", {}).get("stackFrames", [])][:2]
                == ["math::double", "app::main"]
                for m in messages(session)
            ),
            "step into",
        )
        wait_for(
            lambda: any(
                (v["name"], v["value"], v.get("type")) == ("value", "21", "u32")
                for m in messages(session)
                for v in m.get("body", {}).get("variables", [])
            ),
            "argument",
        )
        capture("step")
        resume(session)
        xdo("mousemove", "540", "162", "click", "1")
        wait_for(lambda: b"lib.rs" in xdo("getwindowname", window), "math file")
        time.sleep(0.5)
        edit_expected("42", "43")
        test = "test math / doubles_input"
        args = "test -p math --lib -- --exact doubles_input"
        task(test, args, 101, "right: 43")
        capture("failed")
        xdo("mousemove", "540", "162", "click", "1")
        xdo("key", "ctrl+Home", *(["Down"] * 6), "ctrl+74")
        session = debugger("math / doubles_input", "math::doubles_input", 7)
        if check_sdk:
            assert session.with_suffix(".sdk").read_text().strip() == str(second_sdk)
            print("DAP SDK switch PASS", flush=True)
        resume(session, 101)
        xdo("mousemove", "540", "162", "click", "1")
        edit_expected("43", "42")
        quit_ferron()
        assert process.wait(timeout=8) == 0
        process = subprocess.Popen(["target/debug/ferron", project])
        window = focus_workspace()
        time.sleep(2)
        capture("test-breakpoint")
        session = debugger("math / doubles_input", "math::doubles_input", 7)
        resume(session)
        task(test, args, 0, "1 passed")
        task("run app", "run -p app", 0, "42")

        def focus_editor():
            xdo("mousemove", "540", "162", "click", "1")
            time.sleep(0.3)

        def change_expression(expression):
            focus_editor()
            xdo("key", "ctrl+Home", "Down", "End", "shift+Home")
            xdo("type", expression)
            xdo("key", "ctrl+s")
            wait_for(lambda: expression in library.read_text(), expression)

        change_expression("valeu * 2")
        xdo("key", "alt+Left")
        wait_for(lambda: b"main.rs" in xdo("getwindowname", window), "application tab")
        xdo("key", "ctrl+Home", "Down", "Down", "End", *(["Left"] * 11))
        xdo("type", "Result: ")
        xdo("key", "ctrl+s")
        wait_for(lambda: '"Result: {answer}"' in source.read_text(), "output label")
        task("build workspace", "build --workspace", 101, "E0425")
        xdo("mousemove", "410", "805", "click", "--repeat", "12", "4")
        capture("build-error")
        xdo("mousemove", "168", "744", "keydown", "ctrl")
        time.sleep(0.5)
        xdo("click", "1", "keyup", "ctrl")
        wait_for(lambda: b"lib.rs" in xdo("getwindowname", window), "library tab")
        change_expression("value + value")
        task("build workspace", "build --workspace", 0, "Finished")
        task("run app", "run -p app", 0, "Result: 42")
        focus_editor()
        xdo("key", "alt+96")
        capture("terminal")

        def enter(command):
            xdo("type", "--delay", "8", command)
            xdo("key", "Return")

        enter("sleep 120")
        time.sleep(0.8)
        xdo("key", "ctrl+c")
        time.sleep(0.4)
        enter("echo $? > /tmp/interrupted")
        wait_for(lambda: Path("/tmp/interrupted").exists(), "terminal command")
        assert Path("/tmp/interrupted").read_text().strip() == "130"
        enter("git add math/src/lib.rs")

        def git(*args):
            return subprocess.check_output(
                ["git", *args], cwd=project, text=True
            ).strip()

        wait_for(
            lambda: git("diff", "--cached", "--name-only") == "math/src/lib.rs",
            "stage math",
        )
        enter("git commit -m 'Fix doubling'")
        wait_for(
            lambda: git("log", "-1", "--format=%s") == "Fix doubling", "commit math"
        )
        assert git("show", "--format=", "--name-only", "HEAD") == "math/src/lib.rs"
        assert git("diff", "--name-only") == "app/src/main.rs"
        capture("committed")
        focus_editor()
        quit_ferron()
        assert process.wait(timeout=8) == 0
        unavailable = home / "unavailable"
        (tools / "rust-analyzer").write_text(
            '#!/bin/bash\ntouch "$HOME/unavailable"\nexit 1\n'
        )
        process = subprocess.Popen(["target/debug/ferron", project, source])
        window = focus_workspace()
        wait_for(unavailable.exists, "failed language server startup", 20)
        wait_for(lambda: b"main.rs" in xdo("getwindowname", window), "offline editor")
        focus_editor()
        xdo("key", "ctrl+End", "Return")
        xdo("type", "// offline")
        xdo("key", "ctrl+s")
        wait_for(
            lambda: source.read_text().rstrip().endswith("// offline"),
            "save without LSP",
        )
        print("Save without rust-analyzer PASS")
        quit_ferron()
        assert process.wait(timeout=8) == 0
    finally:
        if process.poll() is None:
            capture("failure")
            process.terminate()
        process.wait(timeout=8)
    print("Rust F4 PASS")


if __name__ == "__main__":
    run_desktop(main)
