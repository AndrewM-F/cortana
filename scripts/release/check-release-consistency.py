#!/usr/bin/env python3
"""Check that every versioned manifest and release-bound fixture matches the Release Please manifest."""

from __future__ import annotations

import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RELEASE_MANIFEST = Path(".release-please-manifest.json")
SHARED_NOTICE = {"@adea-ai/ui": "dist/NOTICE", "@adea-ai/themes": "NOTICE"}
PYTHON_RUNTIME = Path("packaging/runtimes/python")
PYTHON_RUNTIME_PROFILES = ("cpu", "cuda", "rocm")

VERSIONED_PROJECT_MANIFESTS = (
    ("Rust core", Path("Cargo.toml"), "toml-package"),
    ("Connector", Path("pyproject.toml"), "toml-project"),
    ("Web app", Path("apps/web/package.json"), "json"),
)
VERSIONED_JSON_FILES = (("Release Please manifest", Path(".release-please-manifest.json"), "."),)
VERSIONED_PYTHON_FILES = (("Python module", Path("src/cortana/__init__.py")),)
VERSIONED_LOCK_PACKAGES = (
    ("Rust core lock", Path("Cargo.lock"), "cortana"),
    ("Python lock", Path("uv.lock"), "cortana-brain"),
)
BUN_WORKSPACES = (("Bun web workspace", "apps/web", "@cortana/web"),)
RELEASE_BOUND_FIXTURES = (
    ("Live evaluation manifest", Path("eval/live-manifest.example.json"), ("release_version",)),
    (
        "Relationship-quality evidence fixture",
        Path("eval/relationship-quality-private.example.json"),
        ("release_version",),
    ),
)
PYTHON_VERSION_PATTERN = re.compile(
    r"""(?m)^__version__\s*=\s*["'](?P<version>\d+\.\d+\.\d+)["']"""
)
BUN_WORKSPACE_VERSION_PATTERN = (
    r"""(?ms)"{workspace}":\s*\{{\s*"name":\s*"{name}","""
    r"""\s*"version":\s*"(?P<version>\d+\.\d+\.\d+)",[ \t]*// x-release-please-version[ \t]*$"""
)


def current_release_version(root: Path = ROOT) -> str:
    value = json.loads((root / RELEASE_MANIFEST).read_text(encoding="utf-8")).get(".")
    if not isinstance(value, str) or not re.fullmatch(r"\d+\.\d+\.\d+", value):
        raise AssertionError(f"{RELEASE_MANIFEST} has no semantic release version")
    return value


def project_release_versions(root: Path = ROOT) -> dict[str, str]:
    versions: dict[str, str] = {}
    for label, relative_path, format_name in VERSIONED_PROJECT_MANIFESTS:
        path = root / relative_path
        if format_name == "json":
            value = json.loads(path.read_text(encoding="utf-8")).get("version")
        else:
            document = tomllib.loads(path.read_text(encoding="utf-8"))
            section = "package" if format_name == "toml-package" else "project"
            value = document.get(section, {}).get("version")
        if not isinstance(value, str) or not re.fullmatch(r"\d+\.\d+\.\d+", value):
            raise AssertionError(f"{label} manifest has no semantic release version")
        versions[label] = value

    for label, relative_path, key in VERSIONED_JSON_FILES:
        path = root / relative_path
        document = json.loads(path.read_text(encoding="utf-8"))
        value = document.get(key)
        if not isinstance(value, str) or not re.fullmatch(r"\d+\.\d+\.\d+", value):
            raise AssertionError(f"{label} has no semantic release version")
        versions[label] = value

    for label, relative_path in VERSIONED_PYTHON_FILES:
        path = root / relative_path
        match = PYTHON_VERSION_PATTERN.search(path.read_text(encoding="utf-8"))
        value = match.group("version") if match else None
        if value is None:
            raise AssertionError(f"{label} has no semantic release version")
        versions[label] = value

    for label, relative_path, package_name in VERSIONED_LOCK_PACKAGES:
        path = root / relative_path
        document = tomllib.loads(path.read_text(encoding="utf-8"))
        packages = document.get("package")
        if not isinstance(packages, list):
            raise AssertionError(f"{label} has no package table")
        value = next(
            (package.get("version") for package in packages if package.get("name") == package_name),
            None,
        )
        if not isinstance(value, str) or not re.fullmatch(r"\d+\.\d+\.\d+", value):
            raise AssertionError(f"{label} has no semantic release version")
        versions[label] = value

    bun_lock = (root / "bun.lock").read_text(encoding="utf-8")
    for label, workspace, package_name in BUN_WORKSPACES:
        pattern = re.compile(
            BUN_WORKSPACE_VERSION_PATTERN.format(
                workspace=re.escape(workspace),
                name=re.escape(package_name),
            )
        )
        match = pattern.search(bun_lock)
        value = match.group("version") if match else None
        if value is None:
            raise AssertionError(
                f"{label} has no release version with its exact release-updater marker"
            )
        marker = f'"version": "{value}", // x-release-please-version'
        if bun_lock.count(marker) != 1:
            raise AssertionError(
                f"{label} release version must have exactly one release-updater marker"
            )
        versions[label] = value

    return versions


def verify_shared_notice_versions(root: Path = ROOT) -> None:
    """Fail without a registry/install; the unit suite still verifies the real published bodies."""
    notice = (root / "NOTICE").read_text(encoding="utf-8")
    lock = (root / "bun.lock").read_text(encoding="utf-8")
    declared = json.loads((root / "apps/web/package.json").read_text(encoding="utf-8"))[
        "dependencies"
    ]
    for name, file in SHARED_NOTICE.items():
        version = declared.get(name)
        if not isinstance(version, str) or not re.fullmatch(r"\d+\.\d+\.\d+", version):
            raise AssertionError(f"Web app must declare an exact {name} version")
        escaped = re.escape(name)
        direct = re.findall(rf'^\s*"{escaped}": \["{escaped}@([^"]+)"', lock, re.M)
        if direct != [version]:
            raise AssertionError(f"bun.lock must resolve the exact Web app pin {name}@{version}")
        labels = re.findall(rf"^# {escaped} (\S+) published (.+)$", notice, re.M)
        if labels != [(version, file)]:
            raise AssertionError(f"NOTICE must name {name} {version} published {file}")


def verify_python_runtime_pins(root: Path = ROOT) -> None:
    """Check the same direct pin contract as runtime installation, without resolving dependencies."""
    runtime = root / PYTHON_RUNTIME
    catalog = json.loads((runtime / "distributions-v1.json").read_text(encoding="utf-8"))
    profiles = catalog.get("profiles") if isinstance(catalog, dict) else None
    if not isinstance(profiles, dict) or set(profiles) != set(PYTHON_RUNTIME_PROFILES):
        raise AssertionError("runtime catalog must list exactly the cpu, cuda, and rocm profiles")

    differences: list[str] = []
    for name in PYTHON_RUNTIME_PROFILES:
        profile = profiles[name]
        pins = profile.get("direct_dependencies") if isinstance(profile, dict) else None
        if (
            not isinstance(pins, dict)
            or not pins
            or not all(
                key and isinstance(version, str) and version for key, version in pins.items()
            )
        ):
            raise AssertionError(f"{name}: runtime catalog must declare direct dependency pins")
        project_path = runtime / name / "pyproject.toml"
        project = tomllib.loads(project_path.read_text(encoding="utf-8")).get("project")
        dependencies = project.get("dependencies") if isinstance(project, dict) else None
        if not isinstance(dependencies, list) or not all(
            isinstance(item, str) for item in dependencies
        ):
            raise AssertionError(f"{name}: runtime project must declare its direct dependencies")

        expected = {f"{key}=={version}" for key, version in pins.items()}
        actual = set(dependencies)
        if len(actual) != len(dependencies):
            differences.append(f"{name}: runtime project has duplicate direct dependencies")
        if actual != expected:
            missing = ", ".join(sorted(expected - actual)) or "none"
            unexpected = ", ".join(sorted(actual - expected)) or "none"
            differences.append(
                f"{name}: missing from project [{missing}]; unexpected [{unexpected}]"
            )
    if differences:
        raise AssertionError("; ".join(differences))


def release_bound_fixture_versions(root: Path = ROOT) -> dict[str, str]:
    versions: dict[str, str] = {}
    for label, relative_path, fields in RELEASE_BOUND_FIXTURES:
        value: object = json.loads((root / relative_path).read_text(encoding="utf-8"))
        for field in fields:
            if not isinstance(value, dict):
                value = None
                break
            value = value.get(field)
        if not isinstance(value, str) or not re.fullmatch(r"\d+\.\d+\.\d+", value):
            raise AssertionError(f"{label} has no semantic release version")
        versions[label] = value
    return versions


def mismatches(versions: dict[str, str], release_version: str) -> list[str]:
    return [
        f"{label}={version}" for label, version in versions.items() if version != release_version
    ]


def main() -> int:
    errors: list[str] = []
    try:
        release_version = current_release_version()
    except (AssertionError, OSError, json.JSONDecodeError) as exc:
        print(f"Release consistency check failed: {exc}", file=sys.stderr)
        return 1

    try:
        stale = mismatches(project_release_versions(), release_version)
        if stale:
            errors.append(f"project manifests do not match v{release_version}: " + ", ".join(stale))
    except (AssertionError, OSError, json.JSONDecodeError, tomllib.TOMLDecodeError) as exc:
        errors.append(f"project release manifest check failed: {exc}")

    try:
        stale = mismatches(release_bound_fixture_versions(), release_version)
        if stale:
            errors.append(
                f"release-bound evidence fixtures do not match v{release_version}: "
                + ", ".join(stale)
            )
    except (AssertionError, OSError, json.JSONDecodeError) as exc:
        errors.append(f"release-bound evidence fixture check failed: {exc}")

    try:
        verify_shared_notice_versions()
    except (AssertionError, OSError, KeyError, json.JSONDecodeError) as exc:
        errors.append(f"shared NOTICE check failed: {exc}")

    try:
        verify_python_runtime_pins()
    except (AssertionError, OSError, json.JSONDecodeError, tomllib.TOMLDecodeError) as exc:
        errors.append(f"Python runtime direct pins do not match the catalog: {exc}")

    if errors:
        print("Release consistency check failed:", file=sys.stderr)
        for error in errors:
            print(f"- {error}", file=sys.stderr)
        return 1
    print(f"Release consistency check passed for v{release_version}.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
