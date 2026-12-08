"""Verify a decrypted Intel Voice input capsule before the release consumes it.

Usage: python3 verify_intel_voice_capsule.py <plain-capsule.tar> <existing-private-parent>
Outputs only a fresh private directory on success. The tar uses ordinary files
only, paths relative to its root, with no explicit directory entries. The
producer uses COPYFILE_DISABLE=1 and tar --format=ustar with the exact lock,
receipt and two digest-addressed paths in the following constants. No other
files, compression, or explicit directory entries are accepted. Decrypt only
inside the receiver's private temporary directory via an already approved
job-specific transport and identity. This program does not provision either.
Use only the resulting lock and cache for the SDK stage/verify and Intel checks;
never publish the plaintext staging files or pass the private Voice checkout.
"""
import hashlib
import json
import os
import shutil
import stat
import sys
import tarfile
import tempfile
from pathlib import Path

LOCK = "4646849b4dad0f4bde533f529996cef4bc88395c2ed73ac34176e700a7bda85b"
PINS = {
    "adea-voice-helper": ("fac7a727f90a41e14bc9eed34693396a7a017db7af1be28c1bae540660ae5bbd", 562123),
    "adea-transcribe-helper": ("2dafe6b21d1b9e33aab1c727dded8c84b98f97722ff023a0fd3e7a68b39b090b", 4467908),
}
SOURCE = "9346548b2122f0b6f733847bd714e11f032ad262"
PACKAGER = "706c5202a14de6c35fab456966f24b87f56d0657"
TARGET = "macos-x64"
RELEASE = "0.4.0"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def json_object(data):
    def unique(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError("duplicate JSON key")
            result[key] = value
        return result
    result = json.loads(data, object_pairs_hook=unique)
    if not isinstance(result, dict):
        raise TypeError("expected a JSON object")
    return result


def verify(path, parent, *, lock_sha=LOCK, pins=None):
    pins = PINS if pins is None else pins
    expected = {f"cache/{sha}.tar.gz": (n, sha) for sha, n in pins.values()}
    expected["voice-helpers.lock.json"] = (16384, lock_sha)
    expected["receipt.json"] = (16384, None)
    # The carrier must pass an already-decrypted and private file, not a stream
    # or compressed tar. A 64 KiB envelope allowance covers documented metadata.
    max_bytes = sum(n for _, n in pins.values()) + 65536
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode) or not 0 < before.st_size <= max_bytes:
            raise ValueError("unexpected capsule file type or size")
        payload = {}
        with tarfile.open(fileobj=stream, mode="r:") as capsule:
            next_header = 0
            for member in capsule:
                if (member.name not in expected or member.name in payload
                        or member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE)
                        or member.pax_headers or member.issparse()
                        or member.offset != next_header or member.offset_data != next_header + 512):
                    raise ValueError("unexpected, duplicate or non-regular capsule member")
                size, sha = expected[member.name]
                exact_size = member.name.startswith("cache/")
                if not 0 < member.size <= size or (exact_size and member.size != size):
                    raise ValueError("unexpected capsule member size")
                part = capsule.extractfile(member)
                if part is None:
                    raise ValueError("missing capsule member bytes")
                with part:
                    data = part.read(size + 1)
                if len(data) != member.size or (sha is not None and digest(data) != sha):
                    raise ValueError("capsule member digest mismatch")
                payload[member.name] = data
                next_header = member.offset_data + ((member.size + 511) // 512) * 512
                stream.seek(member.offset_data + member.size)
                if any(stream.read(next_header - member.offset_data - member.size)):
                    raise ValueError("nonzero capsule member padding")
            marker = capsule.offset
            if marker != next_header or capsule.pax_headers:
                raise ValueError("unexpected capsule envelope metadata")
        stream.seek(marker)
        padding = stream.read(max_bytes + 1)
        if len(padding) < 1024 or len(padding) % 512 or any(padding):
            raise ValueError("unexpected capsule trailing bytes")
        after = os.fstat(stream.fileno())
        if (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (
            after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns
        ):
            raise ValueError("capsule changed during verification")
    if payload.keys() != expected.keys():
        raise ValueError("capsule missing a required file")
    lock = json_object(payload["voice-helpers.lock.json"])
    if (lock.get("schema") != 1 or lock.get("version") != RELEASE
            or lock.get("base") != "https://voice-cache-only.invalid/"
            or not isinstance(lock.get("helpers"), dict) or lock["helpers"].keys() != pins.keys()):
        raise ValueError("wrong Intel helper lock contract")
    for helper, (sha, n) in pins.items():
        targets = lock["helpers"][helper]
        if not isinstance(targets, dict) or targets.keys() != {TARGET}:
            raise ValueError("lock must contain only the Intel target")
        entry = targets[TARGET]
        if (not isinstance(entry, dict) or entry.get("sha256") != sha or entry.get("bytes") != n
                or entry.get("file") != f"{helper}-{RELEASE}-{TARGET}.tar.gz"):
            raise ValueError("lock entry does not match approved capsule input")
    receipt = json_object(payload["receipt.json"])
    identity = {"schemaVersion": 1, "sourceCommit": SOURCE, "packagerCommit": PACKAGER,
                "release": RELEASE, "target": TARGET, "lockSha256": lock_sha}
    identity["toolchain"] = {"xcode": "Xcode 27.2\nBuild version 27B52",
                             "hostArchitecture": "arm64", "bun": "1.4.5"}
    if receipt != identity or type(receipt["schemaVersion"]) is not int:
        raise ValueError("invalid capsule provenance")
    output = Path(tempfile.mkdtemp(prefix="voice-intel-verified.", dir=parent))
    try:
        output.joinpath("cache").mkdir(mode=0o700)
        # No archive-controlled path is used: all names were exactly matched above.
        for name, data in payload.items():
            dst = os.open(output / name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
            with os.fdopen(dst, "wb") as file:
                file.write(data)
    except BaseException:
        shutil.rmtree(output)
        raise
    return output


if __name__ == "__main__":
    try:
        if len(sys.argv) != 3:
            raise ValueError("expected <plain-capsule.tar> <existing-private-parent>")
        print(verify(sys.argv[1], sys.argv[2]))
    except (ValueError, TypeError, OSError, tarfile.TarError) as error:
        sys.exit(f"Intel Voice capsule rejected: {error}")
