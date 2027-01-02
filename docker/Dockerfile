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
    curl --proto '=https' --proto-redir '=https' -fsSL "$url" -o "$archive"; \
    curl --proto '=https' --proto-redir '=https' -fsSL "$url.sha256" -o "$archive.sha256"; \
    sum=$(sha256sum "$archive"); \
    test "$sum" = "$(cat "$archive.sha256")"; \
    test -z "$expected" || test "${sum%% *}" = "$expected"; \
    curl --proto '=https' --proto-redir '=https' -fsSL "https://raw.githubusercontent.com/enbop/fungi/${FUNGI_REVISION:-$FUNGI_VERSION}/LICENSE" -o LICENSE; \
    echo 'c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4  LICENSE' | sha256sum -c -; \
    tar -xzf "$archive" fungi

FROM downloads AS assets
COPY --chmod=0444 assets.sh /tmp/
RUN mkdir assets && cd assets && sh ../assets.sh

FROM downloads AS tools
ARG TARGETARCH
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) bb=4b355fad07d4fe1f5aa282e949281f8dcb7bcdebb023d7e40f4f8fe475e21e29; \
               util=8eb241ff24b2e1ee9c0373f4fc9bc728b85bf5966c1496154df7da01c0e42f34 ;; \
        arm64) bb=a745b681c0c52e4e0f028e0dab7b85078de1199c1d86c7b4c12502061c24f297; \
               util=c30366915d4dc21106d69c3d5a2bf6b010c4c2ff508a1231ede4620aed9874fc ;; \
        *) exit 1 ;; \
    esac; \
    pool=https://deb.debian.org/debian/pool/main; \
    curl --proto '=https' --proto-redir '=https' -fsSL "$pool/b/busybox/busybox_1.35.0-4+deb12u1+b1_${TARGETARCH}.deb" -o busybox.deb; \
    curl --proto '=https' --proto-redir '=https' -fsSL "$pool/u/util-linux/util-linux_2.38.1-5+deb12u3_${TARGETARCH}.deb" -o util.deb; \
    echo "$bb  busybox.deb" | sha256sum -c -; \
    echo "$util  util.deb" | sha256sum -c -

# Extract only the target binaries and notices. No package scripts or emulation.
FROM --platform=$BUILDPLATFORM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS rootfs
ARG FUNGI_VERSION
COPY --from=tools /tmp/*.deb /tmp/
RUN set -eu; \
    dpkg-deb -x /tmp/busybox.deb /tools; dpkg-deb -x /tmp/util.deb /tools; \
    install -Dm755 /tools/bin/busybox /rootfs/bin/busybox; \
    install -Dm755 /tools/usr/bin/flock /rootfs/bin/flock; \
    docs=/rootfs/opt/fungi/licenses/debian; mkdir -p "$docs"; \
    cp /tools/usr/share/doc/busybox/copyright "$docs/busybox.copyright"; \
    cp /tools/usr/share/doc/util-linux/copyright "$docs/util-linux.copyright"; \
    cp /usr/share/common-licenses/GPL-2 "$docs/"; \
    dir=Fungi; if [ "$FUNGI_VERSION" = nightly ]; then dir=FungiDev; fi; \
    home=/rootfs/home/nonroot; mkdir -p "$home/$dir/workspace" "$home/.fungi-setup-pending"; \
    chmod -R 0700 "$home"; chown -R 65532:65532 "$home"
COPY --from=assets /tmp/assets/ /rootfs/opt/fungi/
COPY --from=unpack /tmp/fungi /rootfs/usr/local/bin/fungi
COPY --from=unpack /tmp/LICENSE /rootfs/opt/fungi/LICENSE
COPY --chmod=0444 first-start.sh /rootfs/opt/fungi/

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
COPY --from=rootfs /rootfs/ /
ENV HOME=/home/nonroot
USER 65532:65532
ENTRYPOINT ["/bin/busybox", "sh", "/opt/fungi/first-start.sh"]
CMD ["daemon"]
HEALTHCHECK --interval=30s --timeout=5s --start-period=90s --start-interval=2s CMD ["/bin/busybox","sh","-c","[ ! -e /home/nonroot/.fungi-setup-pending ] && fungi info id >/dev/null"]
