import hashlib
import tempfile
import unittest
from io import BytesIO
from pathlib import Path
from unittest.mock import Mock

from hosted_desktop_release import Refused
from receive_intel_voice import CAPSULE_URL, MAX_CIPHERTEXT, carrier, download


class IntelCapsuleCarrierTest(unittest.TestCase):
    def test_contract_refuses_wrong_origin_case_query_or_digest(self):
        correct = {
            "INTEL_VOICE_CAPSULE_URL": CAPSULE_URL,
            "INTEL_VOICE_CAPSULE_SHA256": "a" * 64,
        }
        self.assertEqual(carrier(correct), (CAPSULE_URL, "a" * 64))
        for url in (
            CAPSULE_URL + "?private_token=test",
            CAPSULE_URL + "#fragment",
            CAPSULE_URL.replace("0.4.0", "0.4.1"),
            CAPSULE_URL.replace("gitlab.com", "example.invalid"),
        ):
            with self.subTest(url=url), self.assertRaises(Refused):
                carrier({**correct, "INTEL_VOICE_CAPSULE_URL": url})
        for sha in ("", "aa", "F" * 64):
            with self.assertRaises(Refused):
                carrier({**correct, "INTEL_VOICE_CAPSULE_SHA256": sha})

    def test_download_bounds_hashes_and_never_writes_untrusted_bytes(self):
        data = b"synthetic ciphertext"
        sha = hashlib.sha256(data).hexdigest()
        with tempfile.TemporaryDirectory() as work:
            output = Path(work) / "approved.age"
            for text, code, final_url, expected in (
                (data, 302, CAPSULE_URL, sha),
                (data, 200, "https://example.invalid/", sha),
                (data, 200, CAPSULE_URL, "a" * 64),
                (b"x" * (MAX_CIPHERTEXT + 1), 200, CAPSULE_URL, sha),
            ):
                source = BytesIO(text)
                source.status = code
                source.geturl = lambda final=final_url: final
                opener = Mock()
                opener.open.return_value = source
                with self.assertRaises(Refused):
                    download(CAPSULE_URL, expected, output, opener)
                self.assertFalse(output.exists())
            source = BytesIO(data)
            source.status = 200
            source.geturl = lambda: CAPSULE_URL
            opener = Mock()
            opener.open.return_value = source
            download(CAPSULE_URL, sha, output, opener)
            self.assertEqual(output.read_bytes(), data)
            request = opener.open.call_args.args[0]
            self.assertIsNone(request.get_header("Authorization"))
            self.assertIsNone(request.get_header("PRIVATE-TOKEN"))


if __name__ == "__main__":
    unittest.main()
