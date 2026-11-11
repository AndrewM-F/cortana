import sys

import pytest

from cortana.connectors import __main__ as cli


@pytest.mark.parametrize("limit", ["0", "-1"])
def test_drive_rejects_invalid_content_limit_before_token_lookup(
    limit: str, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(
        sys, "argv", ["cortana-connectors", "google-drive", "--max-content-chars", limit]
    )
    monkeypatch.delenv("CORTANA_GOOGLE_TOKEN", raising=False)

    assert cli.entrypoint() == 1
    assert (
        capsys.readouterr().err
        == "connector error: --max-content-chars must be greater than zero\n"
    )
