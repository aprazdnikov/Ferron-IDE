"""Run a JUnit target selected by the Java or Kotlin Tree-sitter query."""

import argparse
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def module_for(language):
    root = Path.cwd()
    source = Path(os.environ["ZED_FILE"]).resolve()
    if root not in source.parents:
        raise SystemExit("The test file is outside the worktree")
    manifests = ("pom.xml",) if language == "java" else ("build.gradle", "build.gradle.kts")
    for folder in source.parents:
        if any((folder / manifest).is_file() for manifest in manifests):
            return folder.relative_to(root)
        if folder == root:
            break
    raise SystemExit(f"No {language} build file above {source}")


def command_for(language, scope, agent):
    def capture(name):
        return os.environ.get(f"ZED_CUSTOM_{language}_{name}_name", "")

    package = capture("package")
    name = capture("class")
    if not name:
        raise SystemExit("Select a JUnit class in the editor")
    outer = capture("outer_class")
    if outer:
        parents = [outer]
        while parent := capture(f"parent_{len(parents)}"):
            parents.append(parent)
        name = "$".join([*parents, name])
    target = f"{package}.{name}" if package else name
    owner = target
    if scope != "class":
        method = capture("method").strip("`")
        if not method or any(char in method for char in "*?,+#"):
            raise SystemExit("Expected a single JUnit method name without filter operators")
        target += ("#" if language == "java" else ".") + method

    module = module_for(language)
    index = None
    service = module / "src/test/resources/META-INF/services/org.junit.jupiter.api.extension.Extension"
    registered = service.is_file() and "ferron.FerronInvocation" in service.read_text().splitlines()
    if scope == "invocation":
        if not registered:
            raise SystemExit("Install FerronInvocation in this JUnit Jupiter test module first")
        index = input("JUnit invocation number (1, 2, ...): ").strip()
        if not index.isascii() or not index.isdecimal() or index.startswith("0"):
            raise SystemExit("Expected a positive invocation number")
    if language == "java":
        maven = "./mvnw" if Path("mvnw").is_file() else "mvn"
        command = [maven, "-B", "-ntp"]
        if module.parts:
            command.extend(["-pl", str(module), "-am"])
        command.extend([f"-Dtest={target}", "test"])
        if index:
            command.extend(["-Djunit.jupiter.extensions.autodetection.enabled=true",
                            f"-Dferron.junit.invocation={index}"])
        if agent:
            command.append(f"-Dmaven.surefire.debug={agent}")
    else:
        task = ":" + ":".join((*module.parts, "test"))
        command = ["./gradlew", task, "--tests", target, "--rerun-tasks", "--console=plain"]
        exact_method = registered and scope != "class"
        if agent or exact_method:
            command.extend(["--init-script", ".zed/ferron-junit.gradle"])
        if exact_method:
            command.append(f"-PferronOwner={owner}")
        if index:
            command.append(f"-PferronInvocation={index}")
        if agent:
            command.append(f"-PferronAgent={agent}")
    return command


def start_debug(language, scope):
    # Surefire can swallow the JDWP banner. Let the JVM signal after binding instead.
    with tempfile.TemporaryDirectory(prefix="ferron-junit-", dir="/tmp") as directory:
        signal = Path(directory) / "signal"
        ready = Path(directory) / "ready"
        signal.write_text(f'#!/bin/sh\necho "$@" > {ready}\n')
        signal.chmod(0o700)
        if not os.access(signal, os.X_OK):
            raise SystemExit("JUnit debugging needs an executable /tmp directory")
        agent = (
            "-agentlib:jdwp=transport=dt_socket,server=y,suspend=y,"
            f"address=127.0.0.1:5005,timeout=30000,launch={signal}"
        )
        command = command_for(language, scope, agent)
        # Zed waits for the build task to exit before sending the DAP attach request.
        with tempfile.NamedTemporaryFile(prefix="ferron-junit-", suffix=".log", delete=False) as log:
            print(f"JUnit output: {log.name}", flush=True)
            process = subprocess.Popen(
                command, start_new_session=True, stdin=subprocess.DEVNULL,
                stdout=log, stderr=subprocess.STDOUT,
            )
        try:
            with open(log.name, errors="replace") as output:
                while process.poll() is None:
                    sys.stdout.write(output.read())
                    sys.stdout.flush()
                    if ready.exists() and ready.read_text().strip() == "dt_socket 5005":
                        return
                    time.sleep(0.1)
                print(output.read())
            raise SystemExit("JUnit exited before the debug JVM was ready")
        finally:
            if process.poll() is None and not ready.exists():
                process.terminate()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("language", choices=["java", "kotlin"])
    parser.add_argument("scope", choices=["method", "class", "invocation"])
    parser.add_argument("--debug", action="store_true")
    args = parser.parse_args()
    if args.debug:
        start_debug(args.language, args.scope)
    else:
        command = command_for(args.language, args.scope, None)
        os.execvp(command[0], command)
