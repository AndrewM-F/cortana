"""Bounded crawl of public websites driven by their sitemaps.

The crawler reads only the pages a site lists in its sitemaps (or the page
URLs it is given), on hosts in an explicit allowlist, and only where the
site's ``robots.txt`` allows it. It never follows links found in pages.
Page count, per-page bytes and total bytes are budgeted, redirects are
followed by hand so every hop is checked against the allowlist, and each
page's HTML becomes Markdown sections split at its headings.

A full crawl (no ``max_documents``) is all or nothing: a budget overrun, a
robots or sitemap failure, or a server or network error raises, so the host
never reconciles a partial snapshot and deletes pages that still exist. A
page that is gone (404 or 410), disallowed by robots, or not HTML is simply
absent, and its document is removed when the host reconciles the complete
crawl.
"""

from __future__ import annotations

import codecs
import contextlib
import datetime as dt
import gzip
import io
import re
import sys
import time
import xml.etree.ElementTree as ElementTree
import zlib
from collections.abc import Callable, Iterable, Iterator
from dataclasses import dataclass, field
from html.parser import HTMLParser
from typing import Any
from urllib.parse import urldefrag, urljoin, urlsplit, urlunsplit

import httpx

from cortana import __version__

from .http import retry_after_seconds
from .model import Document

SOURCE = "website"
USER_AGENT = f"cortana-crawler/{__version__}"
ROBOTS_AGENT = "cortana-crawler"
DEFAULT_MAX_PAGES = 500
DEFAULT_MAX_PAGE_BYTES = 2 * 1024 * 1024
DEFAULT_MAX_TOTAL_BYTES = 64 * 1024 * 1024
MAX_ROBOTS_BYTES = 512 * 1024
MAX_SITEMAP_BYTES = 16 * 1024 * 1024
MAX_SITEMAPS = 64
MAX_SITEMAP_DEPTH = 3
MAX_REDIRECTS = 5
MAX_REQUEST_ATTEMPTS = 3
RETRY_BASE_SECONDS = 0.5
MAX_RETRY_WAIT_SECONDS = 30.0
MAX_CRAWL_DELAY_SECONDS = 5.0
MAX_SECTIONS = 2_000
SKIPPED_ELEMENTS = frozenset(
    {"script", "style", "noscript", "template", "svg", "nav", "footer", "header", "aside", "form"}
)
VOID_ELEMENTS = frozenset(
    {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "wbr"}
)
BLOCK_ELEMENTS = frozenset(
    {
        "p",
        "div",
        "section",
        "article",
        "main",
        "li",
        "ul",
        "ol",
        "table",
        "tr",
        "pre",
        "blockquote",
        "dd",
        "dt",
        "br",
        "hr",
        "address",
        "caption",
        "details",
        "dl",
        "fieldset",
        "figcaption",
        "figure",
        "legend",
        "option",
        "summary",
    }
)
_TRANSIENT_STATUSES = frozenset({429, 500, 502, 503, 504})
_TRANSIENT_TRANSPORT_ERRORS = (
    httpx.TimeoutException,
    httpx.NetworkError,
    httpx.RemoteProtocolError,
)
# The HTML standard looks for the charset in the first 1024 bytes; real pages
# often put it a little later.
META_CHARSET_BYTES = 4096
_CHARSET = re.compile(r"charset\s*=\s*[\"']?([\w.:-]+)")
_META_CHARSET = re.compile(rb"<meta[^>]+charset\s*=\s*[\"']?\s*([A-Za-z0-9_.:-]+)", re.IGNORECASE)
HEADINGS = {f"h{level}": level for level in range(1, 7)}


class CrawlIncomplete(RuntimeError):
    """A full crawl could not finish; the snapshot must not be reconciled."""


# --- Allowlist ---------------------------------------------------------------


def _normalize_host(host: str) -> str:
    return host.strip().rstrip(".").lower()


def host_allowed(host: str, allowed: Iterable[str]) -> bool:
    """``host`` is an allowed domain, or a subdomain of one written ``.domain``."""
    host = _normalize_host(host)
    for entry in allowed:
        entry = _normalize_host(entry)
        if not entry:
            continue
        if entry.startswith("."):
            if host == entry[1:] or host.endswith(entry):
                return True
        elif host == entry:
            return True
    return False


def canonical_url(url: str) -> str | None:
    """The URL without its fragment, with a lower-case scheme and host, or
    ``None`` when it is not an absolute http(s) URL without credentials."""
    try:
        url, _ = urldefrag(url.strip())
        parts = urlsplit(url)
        port = parts.port
    except ValueError:
        return None
    if parts.scheme.lower() not in {"http", "https"} or not parts.hostname:
        return None
    if parts.username is not None or parts.password is not None:
        return None
    host = parts.hostname.lower()
    if ":" in host:
        host = f"[{host}]"
    netloc = host if port is None else f"{host}:{port}"
    return urlunsplit((parts.scheme.lower(), netloc, parts.path or "/", parts.query, ""))


def _resolve_url(base: str, reference: str) -> str | None:
    try:
        return canonical_url(urljoin(base, reference))
    except ValueError:
        return None


# --- robots.txt --------------------------------------------------------------


@dataclass
class RobotsRules:
    """The rules of the ``robots.txt`` group that applies to the crawler.

    Matching follows RFC 9309: the longest matching pattern wins, ``Allow``
    wins a tie, ``*`` matches any run of characters and a trailing ``$``
    anchors the end of the path.
    """

    rules: list[tuple[bool, str]] = field(default_factory=list)
    crawl_delay: float = 0.0
    sitemaps: list[str] = field(default_factory=list)
    disallow_all: bool = False

    def allows(self, url: str) -> bool:
        if self.disallow_all:
            return False
        parts = urlsplit(url)
        path = (parts.path or "/") + (f"?{parts.query}" if parts.query else "")
        best: tuple[int, bool] | None = None
        for allow, pattern in self.rules:
            if not pattern:
                continue
            if _robots_match(pattern, path):
                candidate = (len(pattern), allow)
                if (
                    best is None
                    or candidate[0] > best[0]
                    or (candidate[0] == best[0] and allow and not best[1])
                ):
                    best = candidate
        return True if best is None else best[1]


def _robots_match(pattern: str, path: str) -> bool:
    anchored = pattern.endswith("$")
    if anchored:
        pattern = pattern[:-1]
    expression = ".*".join(re.escape(part) for part in pattern.split("*"))
    return re.match(expression + ("$" if anchored else ""), path) is not None


def parse_robots(body: str) -> RobotsRules:
    """The rules for ``cortana-crawler``, else for ``*``."""
    groups: list[tuple[list[str], list[tuple[bool, str]], float]] = []
    sitemaps: list[str] = []
    agents: list[str] = []
    rules: list[tuple[bool, str]] = []
    delay = 0.0
    in_rules = False
    for raw_line in body.splitlines():
        line = raw_line.split("#", 1)[0].strip()
        if ":" not in line:
            continue
        key, value = (part.strip() for part in line.split(":", 1))
        key = key.lower()
        if key == "sitemap":
            if value:
                sitemaps.append(value)
            continue
        if key == "user-agent":
            if in_rules:
                groups.append((agents, rules, delay))
                agents, rules, delay, in_rules = [], [], 0.0, False
            agents.append(value.lower())
        elif key in {"allow", "disallow"}:
            in_rules = True
            rules.append((key == "allow", value))
        elif key == "crawl-delay":
            in_rules = True
            with contextlib.suppress(ValueError):
                delay = max(0.0, float(value))
    if agents:
        groups.append((agents, rules, delay))
    for wanted in (ROBOTS_AGENT, "*"):
        matched = [group for group in groups if wanted in group[0]]
        if matched:
            merged_rules = [rule for group in matched for rule in group[1]]
            merged_delay = max(group[2] for group in matched)
            return RobotsRules(merged_rules, min(merged_delay, MAX_CRAWL_DELAY_SECONDS), sitemaps)
    return RobotsRules([], 0.0, sitemaps)


# --- HTML to sections --------------------------------------------------------


class _SectionParser(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.title = ""
        self.lang: str | None = None
        self.canonical: str | None = None
        self.robots_meta = ""
        self.sections: list[dict[str, Any]] = [{"heading": None, "level": 0, "anchor": None}]
        self._lines: list[list[str]] = [[]]
        self._text: list[str] = []
        self._skip_depth = 0
        self._stack: list[str] = []
        self._in_title = False
        self._heading: tuple[int, str | None] | None = None
        self._heading_text: list[str] = []
        self._pre_depth = 0

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        attributes = {name.lower(): value or "" for name, value in attrs}
        if tag == "html" and attributes.get("lang"):
            self.lang = attributes["lang"]
        if tag == "meta" and attributes.get("name", "").lower() == "robots":
            self.robots_meta = attributes.get("content", "").lower()
        if tag == "link" and "canonical" in attributes.get("rel", "").lower().split():
            self.canonical = attributes.get("href") or None
        if tag in VOID_ELEMENTS:
            if tag in {"br", "hr"} and not self._skip_depth:
                self._break()
            return
        self._stack.append(tag)
        if self._skip_depth or tag in SKIPPED_ELEMENTS or "hidden" in attributes:
            self._skip_depth += 1
            return
        if tag == "title":
            self._in_title = True
        elif tag in HEADINGS:
            self._break()
            self._heading = (HEADINGS[tag], attributes.get("id") or None)
            self._heading_text = []
        elif tag == "pre":
            self._break()
            self._pre_depth += 1
        elif tag == "li":
            self._break()
            self._text.append("- ")
        elif tag in {"td", "th"}:
            if any(text.strip() for text in self._text):
                self._text.append(" | ")
        elif tag in BLOCK_ELEMENTS:
            self._break()

    def handle_endtag(self, tag: str) -> None:
        if tag in VOID_ELEMENTS or tag not in self._stack:
            return
        # Close elements left open inside this one.
        while self._stack:
            open_tag = self._stack.pop()
            self._close(open_tag)
            if open_tag == tag:
                break

    def _close(self, tag: str) -> None:
        if self._skip_depth:
            self._skip_depth -= 1
            return
        if tag == "title":
            self._in_title = False
        elif tag in HEADINGS and self._heading is not None:
            level, anchor = self._heading
            heading = " ".join("".join(self._heading_text).split())
            self._heading = None
            if heading and len(self.sections) < MAX_SECTIONS:
                self.sections.append({"heading": heading, "level": level, "anchor": anchor})
                self._lines.append([f"{'#' * level} {heading}"])
        elif tag == "pre":
            self._break()
            self._pre_depth = max(0, self._pre_depth - 1)
        elif tag in BLOCK_ELEMENTS:
            self._break()

    def handle_data(self, data: str) -> None:
        if self._skip_depth:
            return
        if self._in_title:
            self.title += data
            return
        if self._heading is not None:
            self._heading_text.append(data)
            return
        self._text.append(data)

    def _break(self) -> None:
        if self._heading is not None:
            # A line break or block inside a heading only separates its words.
            self._heading_text.append(" ")
            return
        text = "".join(self._text)
        self._text = []
        if self._pre_depth:
            lines = [line.rstrip() for line in text.splitlines()]
            block = "\n".join(lines).strip("\n")
        else:
            block = " ".join(text.split())
        if block and block != "-":
            self._lines[-1].append(block)

    def finish(self) -> list[tuple[dict[str, Any], str]]:
        while self._stack:
            self._close(self._stack.pop())
        self._break()
        return [
            (section, "\n\n".join(lines))
            for section, lines in zip(self.sections, self._lines, strict=True)
        ]


@dataclass
class Page:
    title: str
    markdown: str
    sections: list[dict[str, Any]]
    lang: str | None
    canonical: str | None
    noindex: bool


def html_sections(html: str) -> Page:
    """Readable text of an HTML page as Markdown, one section per heading.

    Scripts, styles, navigation, headers, footers, forms and hidden elements
    are dropped. The result is chunked at its headings by the host.
    """
    parser = _SectionParser()
    parser.feed(html)
    parser.close()
    parts = parser.finish()
    sections = [
        section for section, body in parts if section["heading"] is not None or body.strip()
    ]
    markdown = "\n\n".join(body for _, body in parts if body.strip()).strip()
    directives = {item.strip() for item in parser.robots_meta.split(",")}
    return Page(
        title=" ".join(parser.title.split()),
        markdown=markdown,
        sections=sections,
        lang=parser.lang,
        canonical=parser.canonical,
        noindex=bool(directives & {"noindex", "none"}),
    )


# --- Fetching ----------------------------------------------------------------


@dataclass
class _Response:
    url: str
    status: int
    content_type: str
    body: bytes
    last_modified: str | None
    retry_after: str | None


class _Budget:
    def __init__(self, max_total_bytes: int) -> None:
        self.max_total_bytes = max_total_bytes
        self.used = 0

    def take(self, size: int) -> None:
        self.used += size
        if self.used > self.max_total_bytes:
            raise CrawlIncomplete(f"crawl exceeds its byte budget of {self.max_total_bytes}")


class _Fetcher:
    def __init__(
        self,
        client: httpx.Client,
        allowed_domains: list[str],
        budget: _Budget,
        delays: dict[str, float],
    ) -> None:
        self.client = client
        self.allowed = allowed_domains
        self.budget = budget
        self.delays = delays
        self.last_request: dict[str, float] = {}

    def get(
        self, url: str, max_bytes: int, check_redirect: Callable[[str], None] | None = None
    ) -> _Response:
        """GET ``url``, repeating a throttled, failed or dropped request a few times."""
        for attempt in range(MAX_REQUEST_ATTEMPTS):
            delay = RETRY_BASE_SECONDS * float(2**attempt)
            last = attempt + 1 == MAX_REQUEST_ATTEMPTS
            try:
                response = self._get_once(url, max_bytes, check_redirect)
            except _TRANSIENT_TRANSPORT_ERRORS:
                if last:
                    raise
            else:
                if last or response.status not in _TRANSIENT_STATUSES:
                    return response
                delay = max(delay, retry_after_seconds(response.retry_after) or 0.0)
                if delay > MAX_RETRY_WAIT_SECONDS:
                    return response
            time.sleep(delay)
        raise AssertionError("retry loop must return")

    def _get_once(
        self, url: str, max_bytes: int, check_redirect: Callable[[str], None] | None
    ) -> _Response:
        """GET with hand-followed, allowlist-checked redirects and a byte cap.

        ``check_redirect`` sees each redirect target before it is requested
        and raises to refuse it.
        """
        current = url
        for _ in range(MAX_REDIRECTS + 1):
            parts = urlsplit(current)
            host = parts.hostname or ""
            if not host_allowed(host, self.allowed):
                raise PermissionError(f"host is not allowlisted: {host}")
            if check_redirect is not None and current != url:
                check_redirect(current)
            self._pace(parts.netloc)
            with self.client.stream(
                "GET", current, headers={"User-Agent": USER_AGENT, "Accept-Encoding": "gzip"}
            ) as response:
                if response.status_code in {301, 302, 303, 307, 308}:
                    location = response.headers.get("location")
                    target = _resolve_url(current, location or "")
                    if not location or target is None:
                        raise CrawlIncomplete(f"invalid redirect from {current}")
                    current = target
                    continue
                body = bytearray()
                for chunk in response.iter_bytes():
                    body.extend(chunk)
                    if len(body) > max_bytes:
                        raise _TooLarge(current)
                self.budget.take(len(body))
                return _Response(
                    url=current,
                    status=response.status_code,
                    content_type=response.headers.get("content-type", "").lower(),
                    body=bytes(body),
                    last_modified=response.headers.get("last-modified"),
                    retry_after=response.headers.get("retry-after"),
                )
        raise CrawlIncomplete(f"too many redirects from {url}")

    def _pace(self, netloc: str) -> None:
        delay = self.delays.get(netloc, 0.0)
        last = self.last_request.get(netloc)
        if delay and last is not None:
            wait = last + delay - time.monotonic()
            if wait > 0:
                time.sleep(wait)
        self.last_request[netloc] = time.monotonic()


class _TooLarge(Exception):
    pass


class _RobotsUnavailable(Exception):
    """A host's rules are unknown, so its pages can be neither read nor dropped."""


def _decode(response: _Response) -> str:
    """Decode a body by its byte order mark, HTTP charset, or HTML ``<meta>``."""
    body = response.body
    if body.startswith(codecs.BOM_UTF8):
        return body.decode("utf-8-sig", errors="replace")
    if body.startswith((codecs.BOM_UTF16_LE, codecs.BOM_UTF16_BE)):
        return body.decode("utf-16", errors="replace")
    header = _CHARSET.search(response.content_type)
    encoding = header.group(1) if header else ""
    if not encoding and "html" in response.content_type:
        meta = _META_CHARSET.search(body[:META_CHARSET_BYTES])
        encoding = meta.group(1).decode("ascii") if meta else ""
        if encoding.lower().startswith("utf-16"):
            # The tag was readable as ASCII, so the page is not UTF-16.
            encoding = "utf-8"
    if encoding.lower() in {"iso-8859-1", "latin1", "us-ascii", "ascii"}:
        # Browsers read these labels as Windows-1252, and pages rely on it.
        encoding = "cp1252"
    with contextlib.suppress(LookupError, ValueError):
        return body.decode(encoding or "utf-8", errors="replace")
    return body.decode("utf-8", errors="replace")


def _is_xml(content_type: str) -> bool:
    return "xml" in content_type and "html" not in content_type


def _gunzip(body: bytes, limit: int) -> bytes:
    with gzip.GzipFile(fileobj=io.BytesIO(body)) as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise CrawlIncomplete("sitemap exceeds its size limit when decompressed")
    return data


def parse_sitemap(body: bytes) -> tuple[list[tuple[str, str | None]], list[str]]:
    """(page URL, lastmod) entries and nested sitemap URLs of one sitemap.

    Documents with a DTD are refused, so entity expansion cannot amplify a
    small sitemap.
    """
    head = body[:4096].lower()
    if b"<!doctype" in head or b"<!entity" in body.lower():
        raise ValueError("sitemaps with a DTD are not supported")
    root = ElementTree.fromstring(body)

    def local(tag: str) -> str:
        return tag.rsplit("}", 1)[-1]

    def child_text(element: ElementTree.Element, name: str) -> str | None:
        for child in element:
            if local(child.tag) == name and child.text and child.text.strip():
                return child.text.strip()
        return None

    pages: list[tuple[str, str | None]] = []
    nested: list[str] = []
    kind = local(root.tag)
    for entry in root:
        location = child_text(entry, "loc")
        if location is None:
            continue
        if kind == "sitemapindex" and local(entry.tag) == "sitemap":
            nested.append(location)
        elif kind == "urlset" and local(entry.tag) == "url":
            pages.append((location, child_text(entry, "lastmod")))
    if kind not in {"urlset", "sitemapindex"}:
        raise ValueError(f"not a sitemap: {kind}")
    return pages, nested


def _timestamp(value: str | None) -> dt.datetime | None:
    if not value:
        return None
    try:
        parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        try:
            from email.utils import parsedate_to_datetime

            parsed = parsedate_to_datetime(value)
        except (TypeError, ValueError, IndexError):
            return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.UTC)
    try:
        return parsed.astimezone(dt.UTC)
    except OverflowError:
        return None


def fetch_website(
    urls: list[str],
    project: str,
    allowed_domains: list[str] | None = None,
    *,
    client: httpx.Client | None = None,
    max_pages: int = DEFAULT_MAX_PAGES,
    max_page_bytes: int = DEFAULT_MAX_PAGE_BYTES,
    max_total_bytes: int = DEFAULT_MAX_TOTAL_BYTES,
    max_documents: int | None = None,
) -> Iterator[Document]:
    """Crawl the pages the given sitemaps list, or the given page URLs.

    ``urls`` are sitemap URLs (``.xml`` or ``.xml.gz``, or any URL whose
    response is XML) or page URLs. ``allowed_domains`` defaults to the hosts
    of ``urls``; ``.example.com`` also allows its subdomains. Sitemaps named
    in each site's ``robots.txt`` are not crawled unless listed.
    """
    if max_pages <= 0 or max_page_bytes <= 0 or max_total_bytes <= 0:
        raise ValueError("crawl budgets must be greater than zero")
    if max_documents is not None and max_documents <= 0:
        raise ValueError("max_documents must be greater than zero")
    seeds = []
    for url in urls:
        canonical = canonical_url(url)
        if canonical is None:
            raise ValueError(f"not an absolute http(s) URL: {url}")
        seeds.append(canonical)
    if not seeds:
        raise ValueError("at least one sitemap or page URL is required")
    allowed = list(allowed_domains or [])
    if not allowed:
        allowed = sorted({urlsplit(seed).hostname or "" for seed in seeds})
    for seed in seeds:
        if not host_allowed(urlsplit(seed).hostname or "", allowed):
            raise ValueError(f"URL host is not in the domain allowlist: {seed}")
    strict = max_documents is None
    owned = client is None
    http = client or httpx.Client(timeout=30, follow_redirects=False, trust_env=False)
    try:
        yield from _crawl(
            http,
            seeds,
            project,
            allowed,
            max_pages=max_pages,
            max_page_bytes=max_page_bytes,
            budget=_Budget(max_total_bytes),
            max_documents=max_documents,
            strict=strict,
        )
    finally:
        if owned:
            http.close()


def _crawl(
    http: httpx.Client,
    seeds: list[str],
    project: str,
    allowed: list[str],
    *,
    max_pages: int,
    max_page_bytes: int,
    budget: _Budget,
    max_documents: int | None,
    strict: bool,
) -> Iterator[Document]:
    robots: dict[str, RobotsRules] = {}
    delays: dict[str, float] = {}
    fetcher = _Fetcher(http, allowed, budget, delays)

    def rules_for(url: str) -> RobotsRules:
        parts = urlsplit(url)
        origin = f"{parts.scheme}://{parts.netloc}"
        if origin not in robots:
            robots[origin] = _read_robots(fetcher, origin)
            delays[parts.netloc] = robots[origin].crawl_delay
        return robots[origin]

    def check_robots(url: str) -> None:
        rules = rules_for(url)
        if rules.disallow_all:
            raise _RobotsUnavailable(f"robots.txt is unavailable for {url}")
        if not rules.allows(url):
            raise PermissionError(f"robots.txt disallows {url}")

    def incomplete(message: str) -> None:
        if strict:
            raise CrawlIncomplete(f"{message}; refusing partial snapshot")
        print(f"website crawl: {message}", file=sys.stderr)

    # Expand sitemaps breadth-first into an ordered, de-duplicated page list.
    pages: dict[str, str | None] = {}
    seed_pages: dict[str, _Response] = {}
    queue = [(seed, 0) for seed in seeds]
    sitemaps_read = 0
    while queue:
        url, depth = queue.pop(0)
        if not rules_for(url).allows(url):
            incomplete(f"robots.txt disallows {url}")
            continue
        looks_like_sitemap = urlsplit(url).path.lower().endswith((".xml", ".xml.gz"))
        response: _Response | None = None
        if not looks_like_sitemap and depth == 0:
            # Only the response tells whether this is a page or a sitemap. A
            # request that fails is repeated, and reported, with the pages.
            with contextlib.suppress(
                _TooLarge, _RobotsUnavailable, PermissionError, httpx.HTTPError
            ):
                response = fetcher.get(url, max(max_page_bytes, MAX_SITEMAP_BYTES), check_robots)
            if response is None or response.status != 200 or not _is_xml(response.content_type):
                pages.setdefault(url, None)
                if response is not None:
                    seed_pages[url] = response
                continue
        sitemaps_read += 1
        if sitemaps_read > MAX_SITEMAPS:
            incomplete("too many sitemaps")
            break
        try:
            if response is None:
                response = fetcher.get(url, MAX_SITEMAP_BYTES)
        except _TooLarge:
            incomplete(f"sitemap exceeds {MAX_SITEMAP_BYTES} bytes: {url}")
            continue
        except (httpx.HTTPError, PermissionError) as error:
            incomplete(f"sitemap unavailable: {url} ({type(error).__name__})")
            continue
        if response.status != 200:
            incomplete(f"sitemap returned HTTP {response.status}: {url}")
            continue
        body = response.body
        try:
            if body[:2] == b"\x1f\x8b":
                body = _gunzip(body, MAX_SITEMAP_BYTES)
            entries, nested = parse_sitemap(body)
        except (ValueError, ElementTree.ParseError, OSError, EOFError, zlib.error) as error:
            incomplete(f"invalid sitemap: {url} ({error})")
            continue
        for location, lastmod in entries:
            canonical = _resolve_url(url, location)
            if canonical is None or not host_allowed(urlsplit(canonical).hostname or "", allowed):
                continue
            pages.setdefault(canonical, lastmod)
        for location in nested:
            canonical = _resolve_url(url, location)
            if canonical is None or not host_allowed(urlsplit(canonical).hostname or "", allowed):
                continue
            if depth + 1 > MAX_SITEMAP_DEPTH:
                incomplete(f"sitemap nesting exceeds {MAX_SITEMAP_DEPTH}: {canonical}")
                continue
            queue.append((canonical, depth + 1))

    if len(pages) > max_pages:
        if strict:
            raise CrawlIncomplete(
                f"sitemaps list {len(pages)} pages, over the budget of {max_pages}; "
                "refusing partial snapshot"
            )
        print(
            f"website crawl: keeping the first {max_pages} of {len(pages)} pages", file=sys.stderr
        )
    emitted = 0
    for url, lastmod in list(pages.items())[:max_pages]:
        if max_documents is not None and emitted >= max_documents:
            break
        try:
            check_robots(url)
        except PermissionError:
            # Disallowed pages are not indexed; their documents are removed.
            continue
        except _RobotsUnavailable as error:
            incomplete(str(error))
            continue
        try:
            response = seed_pages.pop(url, None)
            if response is None:
                response = fetcher.get(url, max_page_bytes, check_robots)
            elif len(response.body) > max_page_bytes:
                raise _TooLarge(url)
        except _RobotsUnavailable as error:
            incomplete(str(error))
            continue
        except _TooLarge:
            incomplete(f"page exceeds {max_page_bytes} bytes: {url}")
            continue
        except PermissionError as error:
            # A redirect off the allowlist or into a path robots.txt disallows:
            # the page is not indexable here.
            print(f"website crawl: skipping {url} ({error})", file=sys.stderr)
            continue
        except httpx.HTTPError as error:
            incomplete(f"page unavailable: {url} ({type(error).__name__})")
            continue
        if response.status in {404, 410}:
            continue
        if response.status != 200:
            incomplete(f"page returned HTTP {response.status}: {url}")
            continue
        if "html" not in response.content_type:
            continue
        page = html_sections(_decode(response))
        if page.noindex or not page.markdown:
            continue
        updated_at = _timestamp(lastmod) or _timestamp(response.last_modified)
        yield Document(
            source=SOURCE,
            source_id=url,
            title=page.title or url,
            content=page.markdown,
            uri=response.url,
            updated_at=updated_at or dt.datetime.now(dt.UTC),
            project=project,
            metadata={
                "content_type": "text/markdown",
                "url": response.url,
                "site": urlsplit(url).hostname,
                "language": page.lang,
                "sections": page.sections,
                "lastmod": lastmod,
            },
        )
        emitted += 1


def _read_robots(fetcher: _Fetcher, origin: str) -> RobotsRules:
    url = f"{origin}/robots.txt"
    try:
        response = fetcher.get(url, MAX_ROBOTS_BYTES)
    except _TooLarge:
        # RFC 9309: crawlers may stop at a size limit; treat the rest as absent.
        return RobotsRules()
    except PermissionError:
        raise CrawlIncomplete(f"robots.txt redirects off the allowlist: {origin}") from None
    except httpx.HTTPError as error:
        raise CrawlIncomplete(
            f"robots.txt unavailable: {origin} ({type(error).__name__})"
        ) from None
    if 400 <= response.status < 500:
        # No robots.txt: everything is allowed.
        return RobotsRules()
    if response.status != 200:
        # Unreachable robots.txt means complete disallow (RFC 9309, 2.3.1.4).
        return RobotsRules(disallow_all=True)
    return parse_robots(_decode(response))
