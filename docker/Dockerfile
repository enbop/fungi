# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183

FROM --platform=$BUILDPLATFORM curlimages/curl:8.18.0@sha256:d94d07ba9e7d6de898b6d96c1a072f6f8266c687af78a74f380087a0addf5d17 AS downloads
WORKDIR /tmp

FROM downloads AS unpack
ARG FUNGI_VERSION
ARG FUNGI_REVISION
ARG TARGETARCH
ARG AMD64_SHA256
ARG ARM64_SHA256
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) arch=x86_64; expected="${AMD64_SHA256:-}" ;; \
        arm64) arch=aarch64; expected="${ARM64_SHA256:-}" ;; \
        *) echo "Unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    if [ "$FUNGI_VERSION" = nightly ]; then test -n "$FUNGI_REVISION" && test -n "$expected" || exit 1; fi; \
    archive="fungi-linux-${arch}.tar.gz"; \
    url="https://github.com/enbop/fungi/releases/download/${FUNGI_VERSION}/${archive}"; \
    curl --proto '=https' -fsSL "$url" -o "$archive"; \
    curl --proto '=https' -fsSL "$url.sha256" -o "$archive.sha256"; \
    sum=$(sha256sum "$archive"); \
    test "$sum" = "$(cat "$archive.sha256")"; \
    test -z "$expected" || test "${sum%% *}" = "$expected"; \
    curl --proto '=https' -fsSL "https://raw.githubusercontent.com/enbop/fungi/${FUNGI_REVISION:-$FUNGI_VERSION}/LICENSE" -o LICENSE; \
    echo 'c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4  LICENSE' | sha256sum -c -; \
    tar -xzf "$archive" fungi

FROM downloads AS recipes
RUN <<'EOF'
set -eu
mkdir recipes
cd recipes
fetch() {
    curl --proto '=https' --proto-redir '=https' -fsSL "$2" -o "$1"
    printf '%s  %s\n' "$3" "$1" | sha256sum -c -
}
repo=https://github.com/enbop
raw=https://raw.githubusercontent.com/enbop
catalog="$repo/fungi-service-recipes/releases/download/v0.9.1"
fetch filebrowser-lite.fungi.md "$catalog/filebrowser-lite.fungi.md" \
    34477667b7fe6b9d6f65cea2ae4597c4052800df2d456bcb29ac1576159d469f
fetch webdav.fungi.md "$catalog/webdav.fungi.md" \
    15583573525d14d9083db4cbc92ee36bb9d2c117498188bd00bd832f18c6549d
fetch recipes.LICENSE "$raw/fungi-service-recipes/v0.9.1/LICENSE" \
    8117138783473ded1e7d3f02fb50ac31d8c09bcc33f4768edfa2dc27b066646d

# Keep the pinned release name. Only the host helper downloads a component.
sed -i 's|^    url: https://.*/download/\([^/]*\)/\([^/]*\)$|    file: /home/nonroot/.\1-\2|; s/This recipe downloads/The host helper downloads/' *.fungi.md
EOF

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
COPY --from=unpack /tmp/fungi /usr/local/bin/fungi
COPY --from=unpack /tmp/LICENSE /opt/fungi/LICENSE
COPY --from=recipes /tmp/recipes/ /opt/fungi/recipes/
ENV HOME=/home/nonroot
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/fungi"]
CMD ["daemon"]
