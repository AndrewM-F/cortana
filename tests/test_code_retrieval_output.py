from __future__ import annotations

import errno
import importlib.util
import json
import os
import sys
from pathlib import Path
from types import ModuleType

import pytest

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "evaluate-code-retrieval.py"


@pytest.fixture
def evaluator(monkeypatch: pytest.MonkeyPatch) -> ModuleType:
    spec = importlib.util.spec_from_file_location("evaluation_output_test", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    monkeypatch.setattr(module, "evaluate", lambda _manifest: {"synthetic": True})
    return module


def invoke(
    monkeypatch: pytest.MonkeyPatch, module: ModuleType, manifest: Path, output: Path | None
) -> int:
    args = [str(SCRIPT), "--manifest", str(manifest)]
    if output is not None:
        args.extend(["--output", str(output)])
    monkeypatch.setattr(sys, "argv", args)
    return module.main()


def symlink_or_skip(target: Path, link: Path) -> None:
    try:
        link.symlink_to(target)
    except NotImplementedError:
        pytest.skip("symlinks are unavailable")
    except OSError as error:
        if error.errno in {
            errno.EACCES,
            errno.EPERM,
            errno.ENOSYS,
            getattr(errno, "ENOTSUP", None),
        } or getattr(error, "winerror", None) in {50, 1314}:
            pytest.skip("symlinks are unsupported or not permitted")
        raise


def test_stdout_and_fresh_output_work(
    monkeypatch: pytest.MonkeyPatch,
    evaluator: ModuleType,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    manifest = tmp_path / "manifest.json"
    manifest.write_text('{"documents": []}')
    output = tmp_path / "report.json"
    assert invoke(monkeypatch, evaluator, manifest, None) == 0
    assert json.loads(capsys.readouterr().out) == {"synthetic": True}
    assert invoke(monkeypatch, evaluator, manifest, output) == 0
    assert json.loads(output.read_text()) == {"synthetic": True}
    assert manifest.read_text() == '{"documents": []}'


@pytest.mark.parametrize("kind", ["manifest", "hardlink", "symlink", "dangling", "unrelated"])
def test_existing_output_and_input_aliases_are_never_overwritten(
    monkeypatch: pytest.MonkeyPatch, evaluator: ModuleType, tmp_path: Path, kind: str
) -> None:
    manifest = tmp_path / "manifest.json"
    manifest.write_text('{"documents": []}')
    output = tmp_path / "output.json"
    if kind == "manifest":
        output = manifest
    elif kind == "hardlink":
        try:
            os.link(manifest, output)
        except OSError as error:
            if error.errno in {
                errno.EACCES,
                errno.EPERM,
                errno.ENOSYS,
                getattr(errno, "ENOTSUP", None),
            }:
                pytest.skip("hard links are unsupported or not permitted")
            raise
    elif kind == "symlink":
        symlink_or_skip(manifest, output)
    elif kind == "dangling":
        symlink_or_skip(tmp_path / "missing-target", output)
    else:
        output.write_text("existing report")
    with pytest.raises(SystemExit) as error:
        invoke(monkeypatch, evaluator, manifest, output)
    assert error.value.code == 1
    assert manifest.read_text() == '{"documents": []}'
    if kind == "unrelated":
        assert output.read_text() == "existing report"
    if kind in {"symlink", "dangling"}:
        assert output.is_symlink()
    assert not (tmp_path / "missing-target").exists()


def test_competing_file_created_after_evaluation_is_preserved(
    monkeypatch: pytest.MonkeyPatch, evaluator: ModuleType, tmp_path: Path
) -> None:
    manifest = tmp_path / "manifest.json"
    manifest.write_text("{}")
    output = tmp_path / "report.json"

    def evaluate(_manifest: object) -> dict[str, bool]:
        output.write_text("concurrent data")
        return {"synthetic": True}

    monkeypatch.setattr(evaluator, "evaluate", evaluate)
    with pytest.raises(SystemExit) as error:
        invoke(monkeypatch, evaluator, manifest, output)
    assert error.value.code == 1
    assert output.read_text() == "concurrent data"


def test_failed_write_leaves_new_partial_file_for_inspection(
    monkeypatch: pytest.MonkeyPatch, evaluator: ModuleType, tmp_path: Path
) -> None:
    manifest = tmp_path / "manifest.json"
    manifest.write_text("{}")
    output = tmp_path / "report.json"
    original_open = Path.open

    class FailedWrite:
        def __enter__(self):
            self.stream = original_open(output, "x", encoding="utf-8")
            self.stream.write("partial")
            return self

        def write(self, _value: str) -> None:
            raise OSError("synthetic write error")

        def __exit__(self, *_args: object) -> None:
            self.stream.close()

    def fail_open(path: Path, *args: object, **kwargs: object):
        if path == output and args == ("x",):
            return FailedWrite()
        return original_open(path, *args, **kwargs)

    monkeypatch.setattr(Path, "open", fail_open)
    with pytest.raises(OSError, match="synthetic write error"):
        invoke(monkeypatch, evaluator, manifest, output)
    assert output.read_text() == "partial"
    assert manifest.read_text() == "{}"
