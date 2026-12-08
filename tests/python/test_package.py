import json
import tomllib
from importlib.metadata import version
from pathlib import Path

from cortana import __version__

ROOT = Path(__file__).resolve().parents[2]


def test_runtime_version_matches_package_metadata() -> None:
    assert __version__ == version("cortana-brain")


def editable_lock_version(lock: dict) -> str:
    editable = [
        package
        for package in lock["package"]
        if package["name"] == "cortana-brain" and package["source"].get("editable") == "."
    ]
    assert len(editable) == 1, (
        "uv.lock must contain exactly one local editable cortana-brain package"
    )
    return editable[0]["version"]


def test_release_updater_targets_only_the_editable_uv_lock_entry() -> None:
    """Lock regenerations discard comments, so releases must use the TOML entry selector."""
    release_config = json.loads((ROOT / "release-please-config.json").read_text())
    lock_updates = [entry for entry in release_config["extra-files"] if entry["path"] == "uv.lock"]
    assert lock_updates == [
        {
            "type": "toml",
            "path": "uv.lock",
            "jsonpath": (
                "$.package[?(@.name.value == 'cortana-brain' && @.source.editable"
                " && @.source.editable.value == '.')].version"
            ),
        }
    ]


def test_release_manifest_has_one_shared_application_version() -> None:
    manifest = json.loads((ROOT / ".release-please-manifest.json").read_text())
    release_config = json.loads((ROOT / "release-please-config.json").read_text())
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text())
    python = tomllib.loads((ROOT / "pyproject.toml").read_text())
    uv_lock = tomllib.loads((ROOT / "uv.lock").read_text())
    web = json.loads((ROOT / "apps/web/package.json").read_text())
    bun_lock_text = (ROOT / "bun.lock").read_text()

    assert list(manifest) == ["."]
    assert list(release_config["packages"]) == ["."]
    assert {
        manifest["."],
        cargo["package"]["version"],
        python["project"]["version"],
        web["version"],
        editable_lock_version(uv_lock),
        __version__,
    } == {manifest["."]}
    assert (
        bun_lock_text.count('"version": "' + manifest["."] + '", // x-release-please-version') == 1
    )
