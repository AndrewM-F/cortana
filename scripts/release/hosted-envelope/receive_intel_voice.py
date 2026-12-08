"""Receive exact production Voice helpers on the admitted native Intel job."""

import hashlib
import os
import platform
import shutil
import sys
import tarfile
from pathlib import Path

from cortana_admission import candidate_from_environment
from hosted_desktop_release import Refused, require
from production_intel_voice import download
from verify_intel_voice_capsule import verify

VERIFY_PIN = "3c78ff8e20d96bea983ab39c1fa1469a3c07e7e5a725b277f6c2422c03e19496"


def work_directory(env):
    candidate_from_environment(env)
    require(
        env.get("DESKTOP_PLATFORM") == "macos-x64"
        and sys.platform == "darwin"
        and platform.machine() == "x86_64",
        "Intel voice inputs are restricted to native macOS Intel",
    )
    tmp = Path(env["RUNNER_TEMP"]).resolve(strict=True)
    require(tmp.is_dir(), "expected a GitHub runner temporary directory")
    return tmp / "cortana-intel-voice"


def main():
    os.umask(0o077)
    try:
        work = work_directory(os.environ)
        if sys.argv[1:] == ["cleanup"]:
            if work.is_symlink():
                raise Refused("unsafe Intel scratch directory")
            if work.is_dir():
                shutil.rmtree(work)
            return 0
        require(sys.argv[1:] == ["receive"], "expected receive or cleanup")
        verifier = Path(__file__).resolve().with_name("verify_intel_voice_capsule.py")
        require(
            hashlib.sha256(verifier.read_bytes()).hexdigest() == VERIFY_PIN,
            "Intel Voice verifier trust does not match reviewed sources",
        )
        work.mkdir(mode=0o700)
        try:
            plain = work / "voice-intel.tar"
            download(plain)
            result = verify(plain, work)
            plain.unlink()
            result.rename(work / "verified")
        except BaseException:
            shutil.rmtree(work)
            raise
    except (
        Refused,
        OSError,
        ValueError,
        KeyError,
        TypeError,
        tarfile.TarError,
    ):
        print(
            "Cortana Intel Voice input refused; check the pinned production asset.",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
