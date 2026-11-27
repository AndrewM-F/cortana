from __future__ import annotations

import gzip
from collections.abc import Callable
from typing import Any

import httpx
import pytest

from cortana.connectors import website
from cortana.connectors.website import (
    CrawlIncomplete,
    canonical_url,
    fetch_website,
    host_allowed,
    html_sections,
    parse_robots,
    parse_sitemap,
)

SITE = "https://docs.example.test"


def sitemap(*paths: str, lastmod: str | None = None) -> str:
    entries = "".join(
        f"<url><loc>{SITE}{path}</loc>{f'<lastmod>{lastmod}</lastmod>' if lastmod else ''}</url>"
        for path in paths
    )
    return (
        '<?xml version="1.0" encoding="UTF-8"?>'
        f'<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">{entries}</urlset>'
    )


def page(title: str, body: str = "") -> str:
    return (
        f"<html lang='en'><head><title>{title}</title><script>var x = 1;</script></head>"
        "<body><nav>Menu Home About</nav>"
        f"<main><h1 id='top'>{title}</h1><p>Intro for {title}.</p>"
        f"<h2 id='setup'>Setup</h2><p>Install it.</p><ul><li>one</li><li>two</li></ul>{body}</main>"
        "<footer>Copyright</footer></body></html>"
    )


def site(
    routes: dict[str, Any], requests: list[str] | None = None
) -> Callable[[httpx.Request], httpx.Response]:
    def handler(request: httpx.Request) -> httpx.Response:
        url = str(request.url)
        if requests is not None:
            requests.append(url)
        assert request.headers["user-agent"].startswith("cortana-crawler/")
        route = routes.get(url)
        if route is None:
            return httpx.Response(404, request=request)
        if isinstance(route, httpx.Response):
            return route
        if callable(route):
            return route(request)
        content_type = "application/xml" if url.endswith(".xml") else "text/html; charset=utf-8"
        if url.endswith("robots.txt"):
            content_type = "text/plain"
        return httpx.Response(
            200, text=route, headers={"content-type": content_type}, request=request
        )

    return handler


def crawl(routes: dict[str, Any], **kwargs: Any) -> list[Any]:
    with httpx.Client(transport=httpx.MockTransport(site(routes))) as client:
        return list(fetch_website([f"{SITE}/sitemap.xml"], "docs", client=client, **kwargs))


def test_html_becomes_markdown_sections() -> None:
    result = html_sections(page("Guide", "<pre>line 1\n  line 2</pre><div hidden>secret</div>"))
    assert result.title == "Guide"
    assert result.lang == "en"
    assert "Menu" not in result.markdown and "Copyright" not in result.markdown
    assert "var x" not in result.markdown and "secret" not in result.markdown
    assert result.markdown.startswith("# Guide\n\nIntro for Guide.\n\n## Setup")
    assert "- one\n\n- two" in result.markdown
    assert "line 1\n  line 2" in result.markdown
    assert [(s["heading"], s["level"], s["anchor"]) for s in result.sections] == [
        ("Guide", 1, "top"),
        ("Setup", 2, "setup"),
    ]
    assert html_sections("<meta name='robots' content='noindex,follow'><p>x</p>").noindex


def test_robots_longest_match_wins_and_agent_groups_apply() -> None:
    rules = parse_robots(
        "User-agent: other\nDisallow: /\n\n"
        "User-agent: *\nDisallow: /private\nAllow: /private/public\nDisallow: /*.pdf$\n"
        "Crawl-delay: 99\nSitemap: https://docs.example.test/sitemap.xml\n"
    )
    assert rules.allows(f"{SITE}/guide")
    assert not rules.allows(f"{SITE}/private/notes")
    assert rules.allows(f"{SITE}/private/public/page")
    assert not rules.allows(f"{SITE}/files/report.pdf")
    assert rules.allows(f"{SITE}/files/report.pdf?view=1")
    assert rules.crawl_delay == website.MAX_CRAWL_DELAY_SECONDS
    assert rules.sitemaps == ["https://docs.example.test/sitemap.xml"]
    own = parse_robots("User-agent: *\nAllow: /\n\nUser-agent: cortana-crawler\nDisallow: /\n")
    assert not own.allows(f"{SITE}/anything")


def test_allowlist_and_url_canonicalisation() -> None:
    assert host_allowed("docs.example.test", ["docs.example.test"])
    assert not host_allowed("evil.test", ["docs.example.test"])
    assert host_allowed("a.example.test", [".example.test"])
    assert host_allowed("example.test", [".example.test"])
    assert not host_allowed("badexample.test", [".example.test"])
    assert canonical_url("HTTPS://Docs.Example.Test/a#frag") == "https://docs.example.test/a"
    assert canonical_url("ftp://docs.example.test/") is None
    assert canonical_url("https://user:pass@docs.example.test/") is None


def test_sitemaps_with_a_dtd_are_refused() -> None:
    with pytest.raises(ValueError):
        parse_sitemap(b'<?xml version="1.0"?><!DOCTYPE x [<!ENTITY a "b">]><urlset/>')


def test_crawl_respects_robots_allowlist_and_emits_sections() -> None:
    requests: list[str] = []
    routes = {
        f"{SITE}/robots.txt": "User-agent: *\nDisallow: /internal\n",
        f"{SITE}/sitemap.xml": (
            '<?xml version="1.0"?><sitemapindex xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">'
            f"<sitemap><loc>{SITE}/pages.xml.gz</loc></sitemap></sitemapindex>"
        ),
        f"{SITE}/pages.xml.gz": httpx.Response(
            200,
            content=gzip.compress(
                (
                    sitemap("/guide", "/internal/ops", "/gone", "/file.pdf", lastmod="2026-11-01")[
                        : -len("</urlset>")
                    ]
                    + "<url><loc>https://elsewhere.test/page</loc></url></urlset>"
                ).encode()
            ),
            headers={"content-type": "application/gzip"},
        ),
        f"{SITE}/guide": page("Guide"),
        f"{SITE}/internal/ops": page("Ops"),
        f"{SITE}/file.pdf": httpx.Response(
            200, content=b"%PDF", headers={"content-type": "application/pdf"}
        ),
    }
    with httpx.Client(transport=httpx.MockTransport(site(routes, requests))) as client:
        documents = list(fetch_website([f"{SITE}/sitemap.xml"], "docs", client=client))
    assert [document.source_id for document in documents] == [f"{SITE}/guide"]
    document = documents[0]
    assert document.source == "website"
    assert document.title == "Guide"
    assert document.metadata["content_type"] == "text/markdown"
    assert [section["heading"] for section in document.metadata["sections"]] == ["Guide", "Setup"]
    assert document.updated_at.isoformat() == "2026-11-01T00:00:00+00:00"
    assert f"{SITE}/internal/ops" not in requests, "robots.txt disallows it"
    assert all("elsewhere.test" not in url for url in requests), "off the allowlist"


def test_page_budget_refuses_a_partial_full_crawl_but_trims_a_bounded_one() -> None:
    routes = {
        f"{SITE}/sitemap.xml": sitemap("/a", "/b", "/c"),
        f"{SITE}/a": page("A"),
        f"{SITE}/b": page("B"),
        f"{SITE}/c": page("C"),
    }
    with pytest.raises(CrawlIncomplete, match="over the budget"):
        crawl(routes, max_pages=2)
    assert [document.title for document in crawl(routes, max_pages=2, max_documents=2)] == [
        "A",
        "B",
    ]


def test_byte_budgets_are_enforced() -> None:
    routes = {
        f"{SITE}/sitemap.xml": sitemap("/a", "/b"),
        f"{SITE}/a": page("A", "<p>" + "x" * 5_000 + "</p>"),
        f"{SITE}/b": page("B"),
    }
    with pytest.raises(CrawlIncomplete, match="exceeds 2000 bytes"):
        crawl(routes, max_page_bytes=2_000)
    with pytest.raises(CrawlIncomplete, match="byte budget"):
        crawl(routes, max_total_bytes=3_000)


def test_server_errors_fail_a_full_crawl_so_deletes_only_follow_a_complete_one() -> None:
    complete = {
        f"{SITE}/sitemap.xml": sitemap("/a", "/b"),
        f"{SITE}/a": page("A"),
        f"{SITE}/b": page("B"),
    }
    assert [document.title for document in crawl(complete)] == ["A", "B"]
    # /b removed upstream: the complete crawl omits it, so the host's
    # reconciliation deletes it.
    removed = {**complete, f"{SITE}/b": httpx.Response(410)}
    assert [document.title for document in crawl(removed)] == ["A"]
    # A transient failure must not look like a deletion.
    failing = {**complete, f"{SITE}/b": httpx.Response(503)}
    with pytest.raises(CrawlIncomplete, match="HTTP 503"):
        crawl(failing)
    unreachable_robots = {**complete, f"{SITE}/robots.txt": httpx.Response(500)}
    with pytest.raises(CrawlIncomplete, match=r"robots\.txt disallows"):
        crawl(unreachable_robots)


def test_redirects_are_followed_only_within_the_allowlist() -> None:
    routes = {
        f"{SITE}/sitemap.xml": sitemap("/old", "/away"),
        f"{SITE}/old": httpx.Response(301, headers={"location": "/new"}),
        f"{SITE}/new": page("New"),
        f"{SITE}/away": httpx.Response(302, headers={"location": "https://evil.test/x"}),
    }
    documents = crawl(routes)
    assert [(document.source_id, document.uri) for document in documents] == [
        (f"{SITE}/old", f"{SITE}/new")
    ]


def test_seed_validation() -> None:
    with pytest.raises(ValueError):
        list(fetch_website(["file:///etc/passwd"], "docs"))
    with pytest.raises(ValueError, match="allowlist"):
        list(fetch_website([f"{SITE}/sitemap.xml"], "docs", ["other.test"]))
    with pytest.raises(ValueError):
        list(fetch_website([f"{SITE}/sitemap.xml"], "docs", max_pages=0))


def test_page_urls_can_be_crawled_without_a_sitemap(monkeypatch: pytest.MonkeyPatch) -> None:
    from cortana.connectors import __main__ as cli

    routes = {f"{SITE}/only": page("Only")}
    with httpx.Client(transport=httpx.MockTransport(site(routes))) as client:
        documents = list(fetch_website([f"{SITE}/only"], "docs", client=client))
    assert [document.title for document in documents] == ["Only"]

    captured: dict[str, Any] = {}

    def fake_fetch(urls: list[str], project: str, allowed: list[str], **kwargs: Any) -> list[Any]:
        captured.update(urls=urls, project=project, allowed=allowed, **kwargs)
        return []

    monkeypatch.setattr(cli, "fetch_website", fake_fetch, raising=False)
    assert (
        cli.main(
            [
                "--project",
                "docs",
                "website",
                "--url",
                f"{SITE}/sitemap.xml",
                "--allow-domain",
                ".example.test",
                "--max-pages",
                "7",
            ]
        )
        == 0
    )
    assert captured["urls"] == [f"{SITE}/sitemap.xml"]
    assert captured["allowed"] == [".example.test"]
    assert captured["max_pages"] == 7
    assert captured["max_documents"] is None
