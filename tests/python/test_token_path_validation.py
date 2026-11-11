from __future__ import annotations

import os
import re
from pathlib import Path

import pytest

from cortana.connectors import github, google

PROVIDERS = [
    pytest.param(github.validate_token_path, "GitHub", id="github"),
    pytest.param(google.validate_token_path, "Google", id="google"),
]


def _write_token(path: Path, content: bytes = b"token") -> None:
    path.write_bytes(content)
    if os.name == "posix":
        path.chmod(0o600)


@pytest.mark.parametrize(("validate", "provider"), PROVIDERS)
def test_accepts_expanded_owner_only_token_at_size_limit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, validate, provider: str
) -> None:
    home = tmp_path / "home"
    home.mkdir()
    token = home / "token.json"
    _write_token(token, b"x" * (64 * 1024))
    if os.name == "posix":
        token.chmod(0o400)
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("USERPROFILE", str(home))

    assert validate(Path("~/token.json")) == token


@pytest.mark.parametrize(("validate", "provider"), PROVIDERS)
def test_rejects_relative_token_path_with_provider_message(validate, provider: str) -> None:
    with pytest.raises(RuntimeError, match=re.escape(f"{provider} token path must be absolute")):
        validate(Path("relative-token.json"))


@pytest.mark.parametrize(("validate", "provider"), PROVIDERS)
def test_rejects_missing_token_path_with_provider_message(
    tmp_path: Path, validate, provider: str
) -> None:
    path = tmp_path / "missing-token.json"
    with pytest.raises(
        RuntimeError,
        match=re.escape(f"{provider} token file does not exist: {path}"),
    ):
        validate(path)


@pytest.mark.parametrize(("validate", "provider"), PROVIDERS)
def test_rejects_non_regular_token_path_with_provider_message(
    tmp_path: Path, validate, provider: str
) -> None:
    path = tmp_path / "token-directory"
    path.mkdir()

    with pytest.raises(
        RuntimeError,
        match=re.escape(f"{provider} token path is not a regular file: {path}"),
    ):
        validate(path)


@pytest.mark.parametrize(("validate", "provider"), PROVIDERS)
def test_rejects_group_or_other_access_with_provider_message(
    tmp_path: Path, validate, provider: str
) -> None:
    if os.name != "posix":
        pytest.skip("POSIX token permission bits are not available")
    path = tmp_path / "broad-token.json"
    _write_token(path)
    path.chmod(0o640)

    with pytest.raises(
        RuntimeError,
        match=re.escape(f"{provider} token file must be owner-only (mode 600): {path}"),
    ):
        validate(path)


@pytest.mark.parametrize(("validate", "provider"), PROVIDERS)
def test_rejects_oversized_token_with_provider_message(
    tmp_path: Path, validate, provider: str
) -> None:
    path = tmp_path / "oversized-token.json"
    _write_token(path, b"x" * (64 * 1024 + 1))

    with pytest.raises(
        RuntimeError,
        match=re.escape(f"{provider} token file exceeds 65536 bytes: {path}"),
    ):
        validate(path)


@pytest.mark.parametrize("linked_parent", [False, True], ids=["file", "parent"])
@pytest.mark.parametrize(("validate", "provider"), PROVIDERS)
def test_rejects_symlinked_token_paths_with_provider_message(
    tmp_path: Path, validate, provider: str, linked_parent: bool
) -> None:
    target_directory = tmp_path / "real"
    target_directory.mkdir()
    target = target_directory / "token.json"
    _write_token(target)

    try:
        if linked_parent:
            linked = tmp_path / "linked"
            linked.symlink_to(target_directory, target_is_directory=True)
            path = linked / target.name
            linked_component = linked
        else:
            path = tmp_path / "linked-token.json"
            path.symlink_to(target)
            linked_component = path
    except (NotImplementedError, OSError) as error:
        pytest.skip(f"symlinks unavailable: {error}")

    message = f"{provider} token path component must not be a symlink: {linked_component}"
    with pytest.raises(RuntimeError, match=re.escape(message)):
        validate(path)
