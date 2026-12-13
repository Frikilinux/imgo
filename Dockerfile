# syntax=docker/dockerfile:1
#
# The image only packages a prebuilt Linux/musl binary produced by the release
# workflow. Build it after placing the binary at dist/imgo-<arch>:
#
#   docker build --build-arg TARGETARCH=amd64 -t imgo .

FROM alpine:3.21

ARG TARGETARCH
RUN test -n "${TARGETARCH}" \
 || (echo "TARGETARCH is required: pass --build-arg TARGETARCH=amd64|arm64" >&2; exit 1)

RUN addgroup -g 10001 imgo \
 && adduser -u 10001 -D -G imgo -h /data -s /sbin/nologin imgo \
 && mkdir -p /data/data \
 && chown -R imgo:imgo /data

COPY dist/imgo-${TARGETARCH} /usr/local/bin/imgo
RUN chmod 0755 /usr/local/bin/imgo

USER imgo
WORKDIR /data

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
  CMD wget -qO- http://127.0.0.1:8080/healthz >/dev/null || exit 1

ENTRYPOINT ["/usr/local/bin/imgo"]
# No explicit --config: ./config.toml is used when mounted at /data, otherwise
# the built-in defaults plus IMGO__ environment variables apply.
CMD ["serve"]
