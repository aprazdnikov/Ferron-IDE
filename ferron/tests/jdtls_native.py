"""Run Ferron's Java reload and process-tree tests on the host OS."""

import hashlib
import os
import platform
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
JDT = "jdt-language-server-1.63.0-202610191322.tar.gz"
JDT_SHA = "b1f2abe0b3cccb462cf64fb4a5587c7d09df60cf8be7748b152cbd89d018bdc4"
PROXIES = {
    ("Windows", "amd64"): ("windows-x86_64.zip", "545274d1bbf719e29f9d939468b02ff49a4c6befba400f3ee48f67e6d723dff2"),
    ("Darwin", "arm64"): ("darwin-aarch64.tar.gz", "4d008652ea94b1c02243b5d3b47af2489592b76920da1d3867137100ebd58f0d"),
    ("Darwin", "x86_64"): ("darwin-x86_64.tar.gz", "215cc1ef2e192311ae9218fed2c320e44eff74b541fe1b6d37b724f80c777d92"),
    ("Linux", "x86_64"): ("linux-x86_64.tar.gz", "1d37f79b50e3503b665e4debc772f0e753d9a7fc845cd5e4a1d05e9bd860c033"),
}


def unpack(url, digest, directory):
    archive = directory / url.rsplit("/", 1)[1]
    subprocess.run(["curl", "-fsSL", "--retry", "3", "--max-time", "300",
                    "--proto", "=https", "-o", archive, url], check=True)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        raise RuntimeError(f"SHA-256 mismatch for {archive.name}")
    subprocess.run(["tar", "-xf", archive, "-C", directory], check=True)


def test(target, name, env=None, forbidden_messages=()):
    command = ["cargo", "test", "--locked", *target, "--", "--exact", name]
    # Cargo exits successfully even when a renamed test no longer matches.
    listing = subprocess.check_output([*command, "--list"], cwd=ROOT, text=True)
    if f"{name}: test" not in listing.splitlines():
        raise RuntimeError(f"Missing test after upstream changes: {name}")
    result = subprocess.run(
        [*command, "--include-ignored", "--nocapture"], cwd=ROOT, env=env,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    sys.stdout.buffer.write(result.stdout)
    sys.stdout.buffer.flush()
    result.check_returncode()
    for message in forbidden_messages:
        if message.encode() in result.stdout:
            raise RuntimeError(f"{name} logged a channel shutdown error: {message}")


def main():
    host = platform.system(), platform.machine().lower()
    suffix, digest = PROXIES[host]
    print(f"Native target {host}", flush=True)
    subprocess.run(["java", "-version"], check=True)
    lsp = ["-p", "lsp", "--lib"]
    test(lsp, "ferron_process::java_proxy_matches_platform_executable")
    test(lsp, "ferron_process::java_proxy_exit_cleans_up_descendant")
    with tempfile.TemporaryDirectory() as temporary:
        directory = Path(temporary).resolve()
        unpack(f"https://download.eclipse.org/jdtls/milestones/1.63.0/{JDT}", JDT_SHA, directory)
        unpack(f"https://github.com/zed-extensions/java/releases/download/v6.8.30/java-lsp-proxy-{suffix}",
               digest, directory)
        # The bundled Python launcher chooses config_mac even on Apple Silicon.
        if host == ("Darwin", "arm64"):
            shutil.copyfile(directory / "config_mac_arm/config.ini", directory / "config_mac/config.ini")
        proxy = directory / ("java-lsp-proxy.exe" if os.name == "nt" else "java-lsp-proxy")
        proxy.chmod(0o755)
        test(lsp, "ferron_process::jdtls_native::cleanup_during_initialization",
             dict(os.environ, FERRON_JAVA_PROXY=str(proxy), FERRON_PYTHON=sys.executable,
                  FERRON_JDTLS=str(directory / "bin" / "jdtls")))
    test(["-p", "project", "--features", "test-support", "--test", "integration"],
         "lsp_store::test_java_extension_reload_respects_manual_stop",
         dict(os.environ, RUST_LOG="info"),
         forbidden_messages=("cannot read LSP message headers", "Shutdown request failure",
                             "PipeWriter: The channel is closed"))


if __name__ == "__main__":
    main()
