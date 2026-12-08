"""Encrypt a hosted release lane before any public Actions artifact upload.

The release controller gives the worker only a fresh age recipient from the
exact GitLab admission. The corresponding identity stays in protected GitLab.
This protects temporary build bytes, not admission, provenance or publication.
"""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import ssl
import platform
import stat
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.parse
import urllib.request
import zipfile

from hosted_desktop_release import MAX_ASSET, NAME, RECIPIENT, NoRedirect, Refused, require

MANIFEST = 'desktop-build.json'
MAX_MANIFEST = 128 * 1024
MAX_OVERHEAD = 4 * 1024 * 1024


def source_file(path):
    def regular(state):
        return (stat.S_ISREG(state.st_mode) and not getattr(state, 'st_file_attributes', 0)
                & getattr(stat, 'FILE_ATTRIBUTE_REPARSE_POINT', 0))

    try:
        before = os.lstat(path)
        require(regular(before), 'release file must be regular')
        flags = (os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0) |
                 getattr(os, 'O_NONBLOCK', 0) | getattr(os, 'O_BINARY', 0))
        file = os.fdopen(os.open(path, flags), 'rb')
        try:
            opened = os.fstat(file.fileno())
            after = os.lstat(path)
            require(regular(opened) and regular(after) and os.path.samestat(before, opened)
                    and os.path.samestat(opened, after), 'release file changed during open')
        except BaseException:
            file.close()
            raise
        return file
    except OSError as error:
        raise Refused('release file could not be opened') from error


def bounded_read(file, limit):
    data = file.read(limit + 1)
    require(len(data) <= limit, 'release record exceeded its size bound')
    return data


def asset_manifest(data):
    try:
        doc = json.loads(data)
    except (ValueError, UnicodeError):
        raise Refused('invalid desktop build manifest') from None
    require(isinstance(doc, dict) and doc.get('schema') == 'adea/hosted-desktop-build/v1'
            and doc.get('releaseAuthorized') is False and isinstance(doc.get('assets'), list)
            and 0 < len(doc['assets']) < 20, 'not a bounded unsigned desktop build manifest')
    names = set()
    for asset in doc['assets']:
        require(isinstance(asset, dict) and set(asset) == {'name', 'size', 'sha256'},
                'invalid desktop build asset')
        name = asset['name']
        require(isinstance(name, str) and NAME.fullmatch(name) and name != MANIFEST
                and name.casefold() not in names, 'invalid or duplicate desktop build asset name')
        require(type(asset['size']) is int and 0 < asset['size'] < MAX_ASSET
                and isinstance(asset['sha256'], str)
                and re.fullmatch(r'[0-9a-f]{64}', asset['sha256']), 'invalid desktop asset digest or size')
        names.add(name.casefold())
    return doc


def _mkdir_fresh(directory):
    try:
        directory.mkdir(mode=0o700, exist_ok=False)
    except OSError as error:
        raise Refused('release envelope requires a fresh output directory') from error


def _encrypt(age, recipient, source, destination):
    with source_file(source) as inp, destination.open('xb') as out:
        result = subprocess.run(
            [str(age), '--encrypt', '--recipient', recipient],
            stdin=inp, stdout=out, stderr=subprocess.DEVNULL, timeout=300, check=False,
        )
    require(result.returncode == 0 and destination.stat().st_size > 0,
            'desktop release encryption failed')


def seal(age, recipient, source, destination):
    require(isinstance(recipient, str) and RECIPIENT.fullmatch(recipient),
            'expected the exact native age recipient from GitLab admission')
    source, destination = Path(source), Path(destination)
    with source_file(source / MANIFEST) as file:
        doc = asset_manifest(bounded_read(file, MAX_MANIFEST))
    # Verify every declared input before creating any artifact for upload.
    for asset in doc['assets']:
        with source_file(source / asset['name']) as file:
            require(os.fstat(file.fileno()).st_size == asset['size'], 'desktop asset size mismatch')
            digest = hashlib.sha256()
            size = 0
            for chunk in iter(lambda: file.read(1024 * 1024), b''):
                size += len(chunk)
                require(size <= asset['size'], 'desktop input exceeded its declared size')
                digest.update(chunk)
            require(size == asset['size'] and digest.hexdigest() == asset['sha256'],
                    'desktop asset did not match its receipt')
    _mkdir_fresh(destination)
    for asset in doc['assets']:
        _encrypt(age, recipient, source / asset['name'], destination / (asset['name'] + '.age'))
    _encrypt(age, recipient, source / MANIFEST, destination / (MANIFEST + '.age'))
    return doc


def _decrypt(age, identity, source, out, limit):
    with source_file(source) as inp:
        require(os.fstat(inp.fileno()).st_size <= limit + MAX_OVERHEAD,
                'desktop ciphertext exceeded its size bound')
        proc = subprocess.Popen(
            [str(age), '--decrypt', '--identity', str(identity)], stdin=inp,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        )
        digest = hashlib.sha256()
        size = 0
        try:
            with proc.stdout as stream:
                for chunk in iter(lambda: stream.read(1024 * 1024), b''):
                    size += len(chunk)
                    require(size <= limit, 'desktop plaintext exceeded its size bound')
                    digest.update(chunk)
                    out.write(chunk)
            require(proc.wait(timeout=30) == 0, 'desktop release decryption failed')
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
        return size, digest.hexdigest()


def unseal(age, identity, source, destination):
    from io import BytesIO
    identity, source, destination = Path(identity), Path(source), Path(destination)
    with source_file(identity) as f:
        mode = os.fstat(f.fileno())
        require(os.name != 'posix' or (mode.st_mode & 0o077 == 0 and mode.st_uid == os.getuid()),
                'desktop identity is not private to this release account')
    buffer = BytesIO()
    _decrypt(age, identity, source / (MANIFEST + '.age'), buffer, MAX_MANIFEST)
    raw = buffer.getvalue()
    doc = asset_manifest(raw)
    expected = {MANIFEST + '.age'} | {a['name'] + '.age' for a in doc['assets']}
    require({entry.name for entry in source.iterdir()} == expected,
            'desktop envelope contains an undeclared file or is incomplete')
    _mkdir_fresh(destination)
    for asset in doc['assets']:
        path = destination / asset['name']
        with path.open('xb') as output:
            size, digest = _decrypt(age, identity, source / (asset['name'] + '.age'),
                                    output, asset['size'])
        require(size == asset['size'] and digest == asset['sha256'],
                'decrypted desktop asset did not match the build receipt')
    # This commit marker appears only when every decrypted file matches.
    with (destination / MANIFEST).open('xb') as file:
        file.write(raw)
    return doc


def native_target():
    platform_id = {'Darwin': 'macos', 'Linux': 'linux', 'Windows': 'windows'}.get(platform.system())
    arch = {'arm64': 'arm64', 'aarch64': 'arm64', 'x86_64': 'x64', 'amd64': 'x64'}.get(
        platform.machine().lower())
    return f'{platform_id}-{arch}'


@contextmanager
def official_age_response(url):
    # Validate before every network hop, not only after following redirects.
    allowed = ('github.com', 'release-assets.githubusercontent.com')
    context = ssl.create_default_context()
    opener = urllib.request.build_opener(NoRedirect(), urllib.request.HTTPSHandler(context=context))
    for _ in range(4):
        parts = urllib.parse.urlsplit(url)
        require(parts.scheme == 'https' and parts.hostname in allowed
                and parts.username is None and parts.password is None
                and parts.port in (None, 443) and not parts.fragment
                and parts.path.startswith('/') and not parts.path.startswith('//'),
                'invalid or unexpected age download origin')
        request = urllib.request.Request(
            url, headers={'User-Agent': 'adea-desktop-release-envelope'},
        )
        try:
            response = opener.open(request, timeout=30)
        except urllib.error.HTTPError as redirect:
            with redirect:
                location = redirect.headers.get('Location')
                require(redirect.code in (301, 302, 303, 307, 308) and bool(location),
                        'age archive could not be read')
                url = urllib.parse.urljoin(url, location)
            continue
        with response:
            require(response.status == 200, 'age archive could not be read')
            yield response
            return
    raise Refused('too many age download redirects')


def install_age(pins, destination):
    """Get exactly the reviewed official archive and extract only the two age binaries."""
    with source_file(pins) as pin_file:
        policy = json.loads(bounded_read(pin_file, 32 * 1024))
    expected_version = '1.4.0'
    target = native_target()
    pin = policy['targets'].get(target)
    require(policy['version'] == expected_version and isinstance(pin, dict),
            'unsupported native age runner or version')
    name = pin['asset']
    require(isinstance(name, str) and re.fullmatch(r'age-v1\.4\.0-[a-z0-9-]+\.(tar\.gz|zip)', name)
            and type(pin['size']) is int and 0 < pin['size'] < 32 * 1024 ** 2
            and isinstance(pin['sha256'], str) and re.fullmatch(r'[0-9a-f]{64}', pin['sha256']),
            'invalid pinned age archive')
    url = f'https://github.com/FiloSottile/age/releases/download/v{expected_version}/{name}'
    with tempfile.TemporaryDirectory() as temp:
        archive = Path(temp) / name
        with official_age_response(url) as response, archive.open('xb') as out:
            digest = hashlib.sha256()
            count = 0
            for chunk in iter(lambda: response.read(1024 * 1024), b''):
                count += len(chunk)
                require(count <= pin['size'], 'age archive exceeded its pinned size')
                digest.update(chunk)
                out.write(chunk)
        require(count == pin['size'] and digest.hexdigest() == pin['sha256'],
                'age archive did not match its pinned checksum')
        destination = Path(destination)
        _mkdir_fresh(destination)
        windows = name.endswith('.zip')
        mode = zipfile.ZipFile if windows else tarfile.open
        with mode(archive) as bundle:
            for base in ('age', 'age-keygen'):
                executable = base + ('.exe' if windows else '')
                path = 'age/' + executable
                if windows:
                    require(sum(member.filename == path for member in bundle.infolist()) == 1,
                            'ambiguous age zip entry')
                    reader = bundle.open(path)
                else:
                    members = [member for member in bundle.getmembers() if member.name == path]
                    require(len(members) == 1 and members[0].isfile(), 'ambiguous age tar entry')
                    reader = bundle.extractfile(members[0])
                with reader:
                    binary = bounded_read(reader, 24 * 1024 ** 2)
                require(bool(binary), 'empty pinned age executable')
                handle = os.open(destination / executable, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o700)
                with os.fdopen(handle, 'wb') as output:
                    output.write(binary)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    subcommands = parser.add_subparsers(dest='mode', required=True)
    install = subcommands.add_parser('install-age')
    install.add_argument('--pins', required=True, type=Path)
    install.add_argument('--destination', required=True, type=Path)
    for mode, key in (('seal', 'recipient'), ('unseal', 'identity')):
        action = subcommands.add_parser(mode)
        action.add_argument('--age', required=True, type=Path)
        action.add_argument('--' + key, required=True)
        action.add_argument('--source', required=True, type=Path)
        action.add_argument('--destination', required=True, type=Path)
    opts = parser.parse_args(argv)
    try:
        if opts.mode == 'install-age':
            install_age(opts.pins, opts.destination)
        elif opts.mode == 'seal':
            seal(opts.age, opts.recipient, opts.source, opts.destination)
        else:
            unseal(opts.age, opts.identity, opts.source, opts.destination)
    except (Refused, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        # No key material, provider stderr, or local paths belong in public CI logs.
        print('Desktop release envelope refused; check the approved receipt and transport.', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
