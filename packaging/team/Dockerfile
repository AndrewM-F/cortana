FROM rust:1.99.0-trixie@sha256:81015672d6939b0265f09adf96d5de125482bb1330106076956b0518e74edc90 AS runtime-build
WORKDIR /source
COPY Cargo.toml Cargo.lock rust-toolchain.toml build.rs ./
COPY crates crates
COPY src src
COPY packaging packaging
COPY eval eval
COPY apps/desktop-electrobun/release-config.json apps/desktop-electrobun/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/source/target \
    cargo build --release --locked --bin cortana \
    && install -Dm0755 target/release/cortana /out/cortana

FROM ghcr.io/astral-sh/uv:0.13.7@sha256:96f40d3904aad8d0bd010539001d36c8e2188b981e1334471a90c4a1d93bb490 AS uv

FROM python:3.13-slim-trixie@sha256:e48f59cdba69a3cbd9ed2cf0f348d90d45a8d350d98134cf1070bc106ee9ed90 AS connectors
WORKDIR /source
COPY --from=uv /uv /usr/local/bin/uv
COPY pyproject.toml uv.lock README.md ./
COPY src/cortana src/cortana
RUN UV_PROJECT_ENVIRONMENT=/opt/cortana-connectors UV_PYTHON_DOWNLOADS=never \
    uv sync --locked --no-dev --no-editable --extra ingestion

FROM python:3.13-slim-trixie@sha256:e48f59cdba69a3cbd9ed2cf0f348d90d45a8d350d98134cf1070bc106ee9ed90
RUN groupadd --gid 10001 cortana \
    && useradd --uid 10001 --gid cortana --home-dir /var/lib/cortana --no-create-home cortana \
    && install -d -o cortana -g cortana -m 0700 /var/lib/cortana
COPY --from=runtime-build /out/cortana /usr/local/bin/cortana
COPY --from=connectors /opt/cortana-connectors /opt/cortana-connectors
ENV PATH="/opt/cortana-connectors/bin:${PATH}" \
    HOME=/var/lib/cortana XDG_DATA_HOME=/var/lib CORTANA_CONFIG=/var/lib/cortana/config.toml \
    PYTHONDONTWRITEBYTECODE=1
WORKDIR /var/lib/cortana
USER 10001:10001
VOLUME ["/var/lib/cortana"]
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s CMD ["python", "-c", "import urllib.request; urllib.request.build_opener(urllib.request.ProxyHandler({})).open('http://127.0.0.1:7331/healthz', timeout=2).close()"]
ENTRYPOINT ["/usr/local/bin/cortana"]
CMD ["serve", "--no-web"]
