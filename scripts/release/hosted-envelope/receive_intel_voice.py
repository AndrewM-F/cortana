"""Receive the single protected Cortana Intel preview input; never upload it."""

import hashlib
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path
from urllib.request import Request, build_opener

from cortana_admission import candidate_from_environment
from hosted_desktop_release import NoRedirect, Refused, require
from hosted_release_envelope import bounded_read, install_age
from verify_intel_voice_capsule import PINS, verify

CAPSULE_URL = (
    "https://gitlab.com/api/v4/projects/88672280/packages/generic/"
    "desktop-preview-intel/0.4.0/voice-intel.tar.age"
)
AGE_PIN = "a14354df43a877b160ddd759d9c8085ffc812d35abcbb4133475d8caab05343e"
VERIFY_PIN = "3c78ff8e20d96bea983ab39c1fa1469a3c07e7e5a725b277f6c2422c03e19496"
MAX_PLAINTEXT = sum(size for _, size in PINS.values()) + 65536
MAX_CIPHERTEXT = MAX_PLAINTEXT + 65536


def carrier(env):
    url = env.get("INTEL_VOICE_CAPSULE_URL")
    expected = env.get("INTEL_VOICE_CAPSULE_SHA256", "")
    require(
        url == CAPSULE_URL and re.fullmatch(r"[a-f0-9]{64}", expected),
        "missing exact Intel capsule carrier",
    )
    return url, expected


def download(url, expected, output, opener=None):
    request = Request(url, headers={"User-Agent": "cortana-intel-preview"})
    client = build_opener(NoRedirect()) if opener is None else opener
    with client.open(request, timeout=30) as response:
        require(
            response.status == 200 and response.geturl() == CAPSULE_URL,
            "unexpected Intel capsule hosting response",
        )
        payload = bounded_read(response, MAX_CIPHERTEXT)
    require(hashlib.sha256(payload).hexdigest() == expected, "Intel capsule digest mismatch")
    with output.open("xb") as stream:
        stream.write(payload)


def decrypt(age, identity_file, ciphertext, plain):
    with ciphertext.open("rb") as source:
        child = subprocess.Popen(
            [str(age), "--decrypt", "--identity", str(identity_file)],
            stdin=source,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"},
        )
        try:
            assert child.stdout is not None
            with child.stdout:
                payload = bounded_read(child.stdout, MAX_PLAINTEXT)
            require(
                bool(payload) and child.wait(timeout=30) == 0, "Intel capsule decryption failed"
            )
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)
    with plain.open("xb") as output:
        output.write(payload)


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
        identity = os.environ.pop("INTEL_VOICE_AGE_IDENTITY", "").strip()
        require(0 < len(identity) <= 8192, "missing temporary Intel input identity")
        url, expected = carrier(os.environ)
        here = Path(__file__).resolve().parent
        age_pins = here / "hosted-release-age.json"
        verifier = here / "verify_intel_voice_capsule.py"
        require(
            hashlib.sha256(age_pins.read_bytes()).hexdigest() == AGE_PIN
            and hashlib.sha256(verifier.read_bytes()).hexdigest() == VERIFY_PIN,
            "Intel preview verifier trust does not match reviewed sources",
        )
        work.mkdir(mode=0o700)
        try:
            age = work / "native-age"
            install_age(age_pins, age)
            ciphertext = work / "voice-intel.tar.age"
            download(url, expected, ciphertext)
            identity_file = work / "private-identity"
            plain = work / "voice-intel.tar"
            try:
                with identity_file.open("x", encoding="utf-8") as stream:
                    stream.write(identity + "\n")
                identity = ""
                decrypt(age / "age", identity_file, ciphertext, plain)
            finally:
                identity_file.unlink(missing_ok=True)
                ciphertext.unlink(missing_ok=True)
                shutil.rmtree(age)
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
        subprocess.SubprocessError,
    ):
        print(
            "Cortana Intel Voice input refused; check the pinned protected capsule.",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
