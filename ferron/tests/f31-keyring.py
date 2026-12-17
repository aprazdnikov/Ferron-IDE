"""Check Linux credential namespaces in a disposable Secret Service session."""

import os
import secrets
import subprocess
import sys
import tempfile
from pathlib import Path


def check():
    import dbus

    subprocess.run(
        ["gnome-keyring-daemon", "--unlock", "--components=secrets"],
        input=secrets.token_bytes(24).hex().encode(),
        check=True,
    )
    bus = dbus.SessionBus()
    name = "org.freedesktop.secrets"
    prefix = "org.freedesktop.Secret."
    service = dbus.Interface(
        bus.get_object(name, "/org/freedesktop/secrets"), prefix + "Service"
    )
    _, session = service.OpenSession("plain", dbus.String("", variant_level=1))
    collection_path = service.ReadAlias("default")
    assert collection_path != "/"
    collection = dbus.Interface(
        bus.get_object(name, collection_path), prefix + "Collection"
    )
    url = "https://fixture.invalid"
    items = []
    for label, key in [
        ("zed-github-account", url),
        ("ferron-credentials", "ferron:" + url),
    ]:
        properties = dbus.Dictionary(
            {
                prefix + "Item.Label": label,
                prefix + "Item.Attributes": dbus.Dictionary(
                    {"url": key, "username": "fixture"}, signature="ss"
                ),
            },
            signature="sv",
        )
        secret = secrets.token_bytes(16)
        path, prompt = collection.CreateItem(
            properties,
            (
                session,
                dbus.ByteArray(b""),
                dbus.ByteArray(secret),
                "application/octet-stream",
            ),
            True,
        )
        assert prompt == "/"
        items.append((path, key, secret))
    assert items[0][0] != items[1][0]
    for path, key, secret in reversed(items):
        assert list(service.SearchItems({"url": key})[0]) == [path]
        item = dbus.Interface(bus.get_object(name, path), prefix + "Item")
        assert bytes(item.GetSecret(session)[2]) == secret
        assert item.Delete() == "/"
    print("Isolated attributes, replacement, read and removal PASS")


if __name__ == "__main__":
    if not Path("/.dockerenv").exists():
        raise SystemExit("Run through ferron/tests/f5-desktop.sh")
    if len(sys.argv) == 1:
        source = Path("vendor/gpui/crates/gpui_linux/src/linux/platform.rs").read_text()
        assert 'format!("ferron:{url}")' in source
        assert source.count("let url = credential_key(url);") == 3
        with tempfile.TemporaryDirectory() as home:
            subprocess.run(
                ["dbus-run-session", "--", sys.executable, __file__, "isolated"],
                env={
                    "PATH": "/usr/bin:/bin",
                    "HOME": home,
                    "XDG_RUNTIME_DIR": home,
                    "LD_LIBRARY_PATH": os.environ["LD_LIBRARY_PATH"],
                },
                check=True,
            )
    else:
        check()
