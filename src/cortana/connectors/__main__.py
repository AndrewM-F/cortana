from __future__ import annotations

import argparse
import importlib
import io
import itertools
import json
import os
import sys
from collections.abc import Callable, Iterable
from pathlib import Path
from typing import Any, cast

from cortana import __version__

from .model import Document, emit

# Connector modules are imported only when their command runs. A run needs one
# connector, and importing every module (and httpx for local-only connectors)
# costs more process startup than the local connectors' own work on small
# sources. Each name stays a module attribute (PEP 562) so it can be replaced.
_LAZY: dict[str, tuple[str, str]] = {
    "fetch_apple_notes": (".apple_notes", "fetch"),
    "fetch_buzz": (".buzz", "fetch"),
    "BUILTIN_MANIFESTS": (".certification", "BUILTIN_MANIFESTS"),
    "certify_builtin": (".certification", "certify_builtin"),
    "fetch_discord": (".chat", "fetch_discord"),
    "fetch_slack": (".chat", "fetch_slack"),
    "fetch_github": (".github", "fetch"),
    "fetch_gitlab": (".gitlab", "fetch"),
    "fetch_gitlab_activity": (".gitlab_activity", "fetch"),
    "read_project_membership": (".gitlab", "project_membership"),
    "fetch_calendar": (".google", "fetch_calendar"),
    "fetch_drive": (".google", "fetch_drive"),
    "fetch_gmail": (".google", "fetch_gmail"),
    "validate_token_path": (".google", "validate_token_path"),
    "fetch_website": (".website", "fetch_website"),
}
# Options whose value a person writes, so it may start with a dash.
_FREE_TEXT_OPTIONS = frozenset({"--query", "--label", "--folder", "--exclude-folder"})
# Kept in step with ``certification.BUILTIN_MANIFESTS`` by a test, so that
# building the parser does not import the certification harness.
CERTIFIABLE_CONNECTORS = ("discord", "external-reference", "slack")


def __getattr__(name: str) -> Any:
    try:
        module_name, attribute = _LAZY[name]
    except KeyError:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}") from None
    value = getattr(importlib.import_module(module_name, __package__), attribute)
    globals()[name] = value
    return value


def _connector(name: str) -> Any:
    # Module globals first (a loaded or replaced value), then the lazy import.
    value = globals().get(name)
    return __getattr__(name) if value is None else value


def _fetcher(name: str) -> Callable[..., Iterable[Document]]:
    return cast(Callable[..., Iterable[Document]], _connector(name))


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser(prog="python -m cortana.connectors")
    root.add_argument("--project", default="default")
    root.add_argument("--cache-dir", type=Path)
    root.add_argument(
        "--no-cache",
        action="store_true",
        help="disable connector caches for bounded, read-only validation",
    )
    root.add_argument(
        "--max-documents",
        type=int,
        help="stop after emitting this many documents (used by bounded validation)",
    )
    root.add_argument(
        "--version",
        action="store_true",
        help="print connector package version",
    )
    commands = root.add_subparsers(dest="connector", required=False)

    certify = commands.add_parser("certify")
    certify.add_argument("connector_id", choices=CERTIFIABLE_CONNECTORS)

    apple_notes = commands.add_parser("apple-notes")
    apple_notes.add_argument(
        "--folder",
        action="append",
        dest="folders",
        help="include only this Apple Notes folder (repeat for multiple folders)",
    )
    apple_notes.add_argument(
        "--exclude-folder",
        action="append",
        dest="exclude_folders",
        help="exclude this Apple Notes folder (repeat for multiple folders)",
    )

    buzz = commands.add_parser("buzz")
    buzz.add_argument(
        "--root",
        type=Path,
        default=Path.home() / "Library/Application Support/xyz.block.buzz.app",
    )

    slack = commands.add_parser("slack")
    slack.add_argument("--channel", action="append", required=True, dest="channels")
    slack.add_argument("--token-env", default="SLACK_BOT_TOKEN")

    discord = commands.add_parser("discord")
    discord.add_argument("--channel", action="append", required=True, dest="channels")
    discord.add_argument("--token", type=Path, required=True)
    discord.add_argument("--oauth-client", type=Path, required=True)

    github = commands.add_parser("github")
    github.add_argument("--repo", action="append", required=True, dest="repositories")
    github.add_argument("--token", type=Path)
    github.add_argument("--token-env", default="GITHUB_TOKEN")

    gitlab = commands.add_parser("gitlab")
    gitlab.add_argument(
        "--repo",
        action="append",
        required=True,
        dest="repositories",
        help="select namespace/project or add a branch with namespace/project@branch",
    )
    gitlab.add_argument("--token", type=Path)
    gitlab.add_argument("--token-env", default="GITLAB_TOKEN")

    gitlab_activity = commands.add_parser("gitlab-activity")
    gitlab_activity.add_argument("--repo", action="append", required=True, dest="repositories")
    gitlab_activity.add_argument("--token", type=Path)
    gitlab_activity.add_argument("--token-env", default="GITLAB_TOKEN")

    gitlab_members = commands.add_parser("gitlab-membership")
    gitlab_members.add_argument("--repo", required=True)
    gitlab_members.add_argument("--project-id", type=int, required=True)
    gitlab_members.add_argument("--token", type=Path)
    gitlab_members.add_argument("--token-env", default="GITLAB_TOKEN")

    drive = commands.add_parser("google-drive")
    _google_arguments(drive)
    drive.add_argument("--query", default="trashed = false")
    drive.add_argument("--max-content-chars", type=int, default=50_000)
    drive.add_argument(
        "--permission-acl",
        action="store_true",
        help="set each document's ACL from the file's Drive sharing",
    )
    # Keep the root-level option usable before the subcommand while also
    # accepting the conventional `google-drive --max-documents N` form.
    # Suppressing the subparser default prevents an omitted subcommand option
    # from overwriting the root value.
    drive.add_argument("--max-documents", type=int, default=argparse.SUPPRESS)

    website = commands.add_parser("website")
    website.add_argument(
        "--url",
        action="append",
        required=True,
        dest="urls",
        help="a sitemap (.xml or .xml.gz) or page URL to crawl (repeat for several)",
    )
    website.add_argument(
        "--allow-domain",
        action="append",
        dest="allowed_domains",
        help="a host to crawl; .example.com also allows subdomains (default: the URL hosts)",
    )
    website.add_argument("--max-pages", type=int, default=500)
    website.add_argument("--max-page-bytes", type=int, default=2 * 1024 * 1024)
    website.add_argument("--max-total-bytes", type=int, default=64 * 1024 * 1024)

    gmail = commands.add_parser("gmail")
    _google_arguments(gmail)
    gmail.add_argument("--query", default="")
    gmail.add_argument("--label", action="append", dest="labels")

    calendar = commands.add_parser("google-calendar")
    _google_arguments(calendar)
    calendar.add_argument("--query", default="")
    return root


def _join_dashed_values(argv: list[str]) -> list[str]:
    """Write ``--query -label:news`` as ``--query=-label:news``.

    The host passes each option and its value as two arguments, and argparse
    takes a value that starts with a dash for another option. The connectors
    have no short options, so a single dash can only start a value.
    """
    joined: list[str] = []
    for argument in argv:
        if (
            joined
            and joined[-1] in _FREE_TEXT_OPTIONS
            and argument.startswith("-")
            and not argument.startswith("--")
        ):
            joined[-1] = f"{joined[-1]}={argument}"
        else:
            joined.append(argument)
    return joined


def main(argv: list[str] | None = None) -> int:
    arguments = parser().parse_args(_join_dashed_values(sys.argv[1:] if argv is None else argv))
    if arguments.version:
        print(__version__)
        return 0
    if arguments.connector is None:
        raise RuntimeError(
            "a connector command is required; use --version to report package version"
        )
    if arguments.max_documents is not None and arguments.max_documents <= 0:
        raise RuntimeError("--max-documents must be greater than zero")
    if arguments.connector == "google-drive" and arguments.max_content_chars <= 0:
        raise RuntimeError("--max-content-chars must be greater than zero")
    if arguments.connector == "certify":
        report = _connector("certify_builtin")(arguments.connector_id)
        print(report.as_json())
        return 0 if report.approved else 1
    if arguments.connector == "gitlab-membership":
        snapshot = _connector("read_project_membership")(
            arguments.repo,
            arguments.project_id,
            token_env=arguments.token_env,
            token_path=arguments.token,
        )
        print(json.dumps(snapshot, separators=(",", ":")))
        return 0
    documents = _documents(arguments)
    if arguments.max_documents is not None:
        documents = itertools.islice(documents, arguments.max_documents)
    if isinstance(sys.stdout, io.TextIOWrapper):
        # The host reads UTF-8 lines, but a redirected stdout follows the
        # locale, which on Windows cannot encode most scripts. ``replace``
        # turns an unpaired surrogate from a provider into "?".
        sys.stdout.reconfigure(encoding="utf-8", errors="replace", newline="\n")
    count = emit(documents, sys.stdout)
    print(f"connector={arguments.connector} emitted={count}", file=sys.stderr)
    return 0


def _documents(arguments: argparse.Namespace) -> Iterable[Document]:
    if arguments.connector == "apple-notes":
        return _fetcher("fetch_apple_notes")(
            arguments.project,
            max_documents=arguments.max_documents,
            folders=arguments.folders,
            exclude_folders=arguments.exclude_folders,
        )
    if arguments.connector == "buzz":
        return _fetcher("fetch_buzz")(arguments.root, arguments.project, arguments.max_documents)
    if arguments.connector == "slack":
        return _fetcher("fetch_slack")(
            arguments.channels,
            arguments.project,
            token_env=arguments.token_env,
            max_documents=arguments.max_documents,
            cache_dir=None if arguments.no_cache else arguments.cache_dir,
        )
    if arguments.connector == "discord":
        return _fetcher("fetch_discord")(
            arguments.channels,
            arguments.project,
            arguments.token,
            arguments.oauth_client,
            cache_dir=None if arguments.no_cache else arguments.cache_dir,
            max_documents=arguments.max_documents,
        )
    if arguments.connector in {"github", "gitlab", "gitlab-activity"}:
        return _fetcher(f"fetch_{arguments.connector.replace('-', '_')}")(
            arguments.repositories,
            arguments.project,
            token_env=arguments.token_env,
            token_path=arguments.token,
            max_documents=arguments.max_documents,
            cache_dir=None if arguments.no_cache else arguments.cache_dir,
        )
    if arguments.connector == "website":
        return _fetcher("fetch_website")(
            arguments.urls,
            arguments.project,
            arguments.allowed_domains,
            max_pages=arguments.max_pages,
            max_page_bytes=arguments.max_page_bytes,
            max_total_bytes=arguments.max_total_bytes,
            max_documents=arguments.max_documents,
        )
    token_path = _token_path(arguments)
    if arguments.connector == "google-drive":
        return _fetcher("fetch_drive")(
            token_path,
            arguments.project,
            arguments.query,
            cache_dir=None if arguments.no_cache else arguments.cache_dir,
            max_content_chars=arguments.max_content_chars,
            max_documents=arguments.max_documents,
            permission_acl=arguments.permission_acl,
        )
    if arguments.connector == "gmail":
        return _fetcher("fetch_gmail")(
            token_path,
            arguments.project,
            arguments.query,
            arguments.labels,
            cache_dir=None if arguments.no_cache else arguments.cache_dir,
            max_documents=arguments.max_documents,
        )
    if arguments.connector == "google-calendar":
        return _fetcher("fetch_calendar")(
            token_path,
            arguments.project,
            arguments.query,
            cache_dir=None
            if arguments.no_cache or arguments.max_documents is not None
            else arguments.cache_dir,
            max_documents=arguments.max_documents,
        )
    raise RuntimeError(f"unsupported connector: {arguments.connector}")


def _google_arguments(command: argparse.ArgumentParser) -> None:
    command.add_argument("--token", type=Path)
    command.add_argument("--token-env", default="CORTANA_GOOGLE_TOKEN")


def _token_path(arguments: argparse.Namespace) -> Path:
    path = arguments.token or os.environ.get(arguments.token_env)
    if not path:
        raise RuntimeError(f"--token or {arguments.token_env} is required")
    return Path(_connector("validate_token_path")(Path(path)))


class _NoHttpError(Exception):
    """Stands in for ``httpx.HTTPError`` when no connector imported httpx."""


def _http_error() -> type[Exception]:
    # Evaluated only while an exception propagates. A connector that raised an
    # httpx error necessarily imported httpx first.
    httpx = sys.modules.get("httpx")
    return httpx.HTTPError if httpx is not None else _NoHttpError


def entrypoint() -> int:
    try:
        return main()
    # ValueError covers JSONDecodeError; malformed provider or supervisor
    # payloads must surface as a connector error, not a traceback.
    except (OSError, RuntimeError, ValueError, KeyError, _http_error()) as error:
        print(f"connector error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(entrypoint())
