# syntax=docker/dockerfile:1

FROM --platform=$BUILDPLATFORM busybox:1.37 AS unpack
ARG FUNGI_VERSION
ARG TARGETARCH
# Match the Linux archive names on GitHub Releases.
ENV ARCH=${TARGETARCH/amd64/x86_64}
ENV ARCHIVE=fungi-linux-${ARCH/arm64/aarch64}.tar.gz
ENV URL=https://github.com/enbop/fungi/releases/download/${FUNGI_VERSION}/${ARCHIVE}
ADD ${URL} ${URL}.sha256 /
RUN sha256sum -c "${ARCHIVE}.sha256" && tar -xzf "${ARCHIVE}" fungi

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=unpack /fungi /usr/local/bin/fungi
ENV HOME=/home/nonroot
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/fungi"]
CMD ["daemon"]
