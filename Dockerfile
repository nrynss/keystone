# Keystone's hosted image: the public-mode server (`keystone serve --http --public-host ...`)
# with the dashboard and the bge embedding model built in. See docs/hosting.md.
#
#   docker build --build-arg KEYSTONE_COMMIT="$(git rev-parse HEAD)" -t keystone .
#
# Every base image is pinned by tag and digest. The Rust tag must match RUST_TOOLCHAIN in
# .github/workflows/ci.yml (image.yml checks it). The file sticks to what Docker's legacy builder
# understands (no RUN --mount, no heredocs), so a plain `docker build` works without buildx.

# --- 1. The dashboard (web/build/), embedded in the binary by build.rs -------------------------
# Node matches the default of .github/actions/web-build (https://nodejs.org/dist/index.json).
FROM node:24.24.0-trixie-slim@sha256:dba4ec110a0d6a2f5c030319586a231e634325e344b80577e25f9cbf303aa6f7 AS web
WORKDIR /src/web
# npm ci runs the `prepare` script (svelte-kit sync), which reads the sources, so they go in first.
COPY web/ ./
RUN npm ci --no-audit --no-fund \
 && npm run build \
 && test -f build/index.html \
 && grep -q '_app/immutable/' build/index.html

# --- 2. The bge model, in the cache layout fastembed reads -----------------------------------
# fastembed (via hf-hub) looks for models--Xenova--bge-small-en-v1.5/refs/main, then
# snapshots/<that revision>/<file>, under FASTEMBED_CACHE_DIR; a file found there is never
# downloaded. The five files are the ones fastembed 7.8 loads for BGESmallENV15. The revision and
# checksums pin the exact weights (https://huggingface.co/api/models/Xenova/bge-small-en-v1.5).
FROM rust:1.100.1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 AS model
ARG HF_REPO=Xenova/bge-small-en-v1.5
ARG HF_REVISION=ea104dacec62c0de699686887e3f920caeb4f3e3
WORKDIR /models/models--Xenova--bge-small-en-v1.5
RUN set -eu; \
    snap="snapshots/${HF_REVISION}"; \
    mkdir -p refs "${snap}/onnx"; \
    for f in config.json special_tokens_map.json tokenizer.json tokenizer_config.json onnx/model.onnx; do \
      curl -fsSL --retry 3 -o "${snap}/${f}" "https://huggingface.co/${HF_REPO}/resolve/${HF_REVISION}/${f}"; \
    done; \
    printf '%s' "${HF_REVISION}" > refs/main; \
    cd "${snap}"; \
    printf '%s  %s\n' \
      fa73f90bf92c8cace1fbcb709626306f2bdbc9ea3e5b5f94b440df9b6aa56350 config.json \
      b6d346be366a7d1d48332dbc9fdf3bf8960b5d879522b7799ddba59e76237ee3 special_tokens_map.json \
      d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66 tokenizer.json \
      9261e7d79b44c8195c1cada2b453e55b00aeb81e907a6664974b4d7776172ab3 tokenizer_config.json \
      828e1496d7fabb79cfa4dcd84fa38625c0d3d21da474a00f08db0f559940cf35 onnx/model.onnx \
      | sha256sum -c -; \
    chmod -R a+rX /models

# --- 3. The binary ----------------------------------------------------------------------------
# Trixie's glibc (2.41) is newer than the 2.39 floor of ONNX Runtime's prebuilt static library,
# which ort's build script downloads (ort-download-binaries) and links in. The runtime image is
# also Debian 13, so the binary's glibc and libstdc++ needs are met there.
FROM rust:1.100.1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/ src/
COPY queries/ queries/
COPY auth_queries/ auth_queries/
COPY tests/ tests/
COPY examples/ examples/
COPY --from=web /src/web/build/ web/build/
# The commit /healthz reports. build.rs reads KEYSTONE_COMMIT (the context has no .git).
ARG KEYSTONE_COMMIT=unknown
ENV CARGO_TERM_COLOR=never
# target/ and the downloads are removed in the same step, so the layer holds only the binary.
RUN cargo build --release --locked --bin keystone \
 && install -m 0755 target/release/keystone /usr/local/bin/keystone \
 && rm -rf target /usr/local/cargo/registry /root/.cache/ort.pyke.io \
 && /usr/local/bin/keystone --version

# --- 4. Runtime: distroless, non-root -----------------------------------------------------------
# cc-debian13 carries glibc 2.41, libstdc++ and libgcc_s, which the binary links dynamically.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
ARG KEYSTONE_COMMIT=unknown
LABEL org.opencontainers.image.title="keystone" \
      org.opencontainers.image.description="Keystone MCP server, hosted (public) mode" \
      org.opencontainers.image.source="https://github.com/nrynss/keystone" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.revision="${KEYSTONE_COMMIT}"
COPY --from=build /usr/local/bin/keystone /usr/local/bin/keystone
COPY --from=model /models /models
# The model is read from here and never downloaded. HF_HOME would override it: leave it unset.
ENV FASTEMBED_CACHE_DIR=/models
WORKDIR /data
USER 65532:65532
EXPOSE 7878
# The fixed part of public mode. CMD supplies the host and client-address header; deploy/
# docker-run.sh passes the full set (sign-in, email, limits).
ENTRYPOINT ["/usr/local/bin/keystone", "serve", "--http", "--data", "/data", "--addr", "0.0.0.0:7878", "--embedder", "bge"]
CMD ["--public-host", "keystone.nryn.dev", "--client-ip-header", "CF-Connecting-IP"]
