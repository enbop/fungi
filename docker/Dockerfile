# syntax=docker/dockerfile:1

FROM --platform=$BUILDPLATFORM curlimages/curl:8.18.0 AS unpack
ARG FUNGI_VERSION
ARG TARGETARCH
WORKDIR /tmp
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) arch=x86_64 ;; \
        arm64) arch=aarch64 ;; \
        *) echo "Unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    archive="fungi-linux-${arch}.tar.gz"; \
    url="https://github.com/enbop/fungi/releases/download/${FUNGI_VERSION}/${archive}"; \
    curl --proto '=https' -fsSL "$url" -o "$archive"; \
    curl --proto '=https' -fsSL "$url.sha256" -o "$archive.sha256"; \
    sha256sum -c "$archive.sha256"; \
    tar -xzf "$archive" fungi

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=unpack /tmp/fungi /usr/local/bin/fungi
ENV HOME=/home/nonroot
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/fungi"]
CMD ["daemon"]
