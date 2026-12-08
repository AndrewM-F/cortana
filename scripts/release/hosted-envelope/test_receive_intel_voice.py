import hashlib
import tarfile
import tempfile
import unittest
from io import BytesIO
from pathlib import Path
from unittest.mock import Mock, patch
from urllib.error import HTTPError

from hosted_desktop_release import Refused
from production_intel_voice import ASSET, capsule_from_release, download

PAYLOAD = b"known fixture"


def response(payload, url=ASSET, encoding="identity"):
    result = BytesIO(payload)
    result.status = 200
    result.geturl = lambda: url
    result.headers = {"Content-Encoding": encoding}
    return result


def tar_fixture(*, name="voice-intel.tar", link=False, extra=False):
    result = BytesIO()
    with tarfile.open(fileobj=result, mode="w") as writer:
        capsule = tarfile.TarInfo(name)
        if link:
            capsule.type = tarfile.SYMTYPE
            capsule.linkname = "THIRD-PARTY-NOTICES.txt"
            writer.addfile(capsule)
        else:
            capsule.size = len(PAYLOAD)
            writer.addfile(capsule, BytesIO(PAYLOAD))
        notice = tarfile.TarInfo("THIRD-PARTY-NOTICES.txt")
        notice.size = 3
        writer.addfile(notice, BytesIO(b"MIT"))
        if extra:
            writer.addfile(tarfile.TarInfo("extra"))
    return result.getvalue()


class ProductionIntelVoiceTest(unittest.TestCase):
    def test_accepts_only_exact_regular_capsule_and_notice(self):
        digest = hashlib.sha256(PAYLOAD).hexdigest()
        self.assertEqual(
            capsule_from_release(tar_fixture(), size=len(PAYLOAD), sha=digest), PAYLOAD
        )
        for invalid in (
            tar_fixture(name="../voice-intel.tar"),
            tar_fixture(link=True),
            tar_fixture(extra=True),
        ):
            with self.assertRaises(Refused):
                capsule_from_release(invalid, size=len(PAYLOAD), sha=digest)
        with self.assertRaises(Refused):
            capsule_from_release(tar_fixture(), size=len(PAYLOAD), sha="0" * 64)

    def test_reads_only_pinned_bytes_and_sends_no_authentication(self):
        expected = hashlib.sha256(PAYLOAD).hexdigest()
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "helper.tar"
            for invalid in (PAYLOAD[:-1], PAYLOAD + b"x", b"x" * len(PAYLOAD)):
                client = Mock()
                client.open.return_value = response(invalid)
                with self.assertRaises(Refused):
                    download(path, opener=client, size=len(PAYLOAD), sha=expected)
                self.assertFalse(path.exists())
            client = Mock()
            client.open.return_value = response(PAYLOAD)
            with patch(
                "production_intel_voice.capsule_from_release", return_value=PAYLOAD
            ) as decode:
                download(path, opener=client, size=len(PAYLOAD), sha=expected)
                decode.assert_called_once_with(PAYLOAD)
            self.assertEqual(path.read_bytes(), PAYLOAD)
            request = client.open.call_args.args[0]
            self.assertEqual(request.full_url, ASSET)
            self.assertIsNone(request.get_header("Authorization"))

    def test_refuses_every_redirect_wrong_response_origin_and_compression(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "helper.tar"
            client = Mock()
            client.open.side_effect = HTTPError(
                ASSET, 302, "", {"Location": "https://example.invalid/"}, BytesIO()
            )
            with self.assertRaises(HTTPError):
                download(path, opener=client)
            client.open.assert_called_once()
            for invalid in (
                response(PAYLOAD, "https://example.invalid/"),
                response(PAYLOAD, encoding="gzip"),
            ):
                client = Mock()
                client.open.return_value = invalid
                with self.assertRaises(Refused):
                    download(path, opener=client)
                self.assertFalse(path.exists())
