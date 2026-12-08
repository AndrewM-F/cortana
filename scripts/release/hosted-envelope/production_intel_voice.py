"""Read the pinned Voice release over HTTPS without build-runner credentials."""

import hashlib
import io
import sys
import tarfile
from pathlib import Path
from urllib.request import Request, build_opener

from hosted_desktop_release import NoRedirect, Refused, require
from hosted_release_envelope import bounded_read

SIZE = 5_058_560
SHA256 = "4fb09454f40484d51bf75359c752cc1778ee1917ce021259be6e3c3c3ce737b5"
ASSET = f"https://adea.dev/releases/voice/desktop-intel-helper/0.4.0/voice-intel-{SHA256}.tar"
CAPSULE_SIZE = 5_038_080
CAPSULE_SHA256 = "4b8821e146d03ca0c2ad8e6cf979506a95a36f8b35f6c31a52ce20122f131b98"


def capsule_from_release(raw, *, size=CAPSULE_SIZE, sha=CAPSULE_SHA256):
    """Select the exact capsule; never extract arbitrary paths from the release archive."""
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as release:
        payload, notice, extra = release.next(), release.next(), release.next()
        require(
            payload is not None
            and payload.name == "voice-intel.tar"
            and payload.isreg()
            and payload.size == size
            and notice is not None
            and notice.name == "THIRD-PARTY-NOTICES.txt"
            and notice.isreg()
            and 0 < notice.size <= 32_768
            and extra is None,
            "unexpected Intel Voice archive members",
        )
        with release.extractfile(payload) as stream:
            capsule = bounded_read(stream, size)
    require(
        len(capsule) == size and hashlib.sha256(capsule).hexdigest() == sha,
        "Intel Voice capsule size or digest mismatch",
    )
    return capsule


def download(output, *, opener=None, size=SIZE, sha=SHA256):
    client = opener if opener is not None else build_opener(NoRedirect())
    request = Request(
        ASSET, headers={"User-Agent": "adea-voice-intel-build", "Accept-Encoding": "identity"}
    )
    with client.open(request, timeout=45) as response:
        require(
            response.status == 200
            and response.geturl() == ASSET
            and response.headers.get("Content-Encoding", "identity") == "identity",
            "unexpected Intel Voice asset response",
        )
        raw = bounded_read(response, size)
    require(
        len(raw) == size and hashlib.sha256(raw).hexdigest() == sha,
        "Intel Voice release size or digest mismatch",
    )
    capsule = capsule_from_release(raw)
    with output.open("xb") as file:
        file.write(capsule)


if __name__ == "__main__":
    try:
        require(len(sys.argv) == 2, "expected exact Intel asset output path")
        download(Path(sys.argv[1]))
    except (Refused, ValueError, OSError, tarfile.TarError):
        print("Pinned production Intel Voice asset could not be verified.", file=sys.stderr)
        sys.exit(1)
