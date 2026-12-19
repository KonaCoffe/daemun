# syntax=docker/dockerfile:1
# Daemun for Linux containers: the web console is built first and embedded in the binary,
# then daemun and daemun-agent run from a slim Debian image as an unprivileged user.
#
#   docker build -t daemun .
#   docker run -d -p 2222:2222 -p 8022:8022 \
#     -v daemun-data:/var/lib/daemun -v daemun-sftp:/srv/sftp --name daemun daemun
#
# See packaging/docker/README.md.

FROM node:22-bookworm-slim AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
COPY --from=web /src/web/dist web/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p daemun -p daemun-agent \
 && install -Dm755 target/release/daemun /out/daemun \
 && install -Dm755 target/release/daemun-agent /out/daemun-agent

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates openssl tini \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --system --gid 10001 daemun \
 && useradd --system --uid 10001 --gid daemun --home-dir /var/lib/daemun --shell /bin/sh daemun \
 && install -d -o daemun -g daemun -m 0700 /var/lib/daemun \
 && install -d -o daemun -g daemun -m 0755 /srv/sftp
COPY --from=build /out/daemun /out/daemun-agent /usr/local/bin/
COPY packaging/docker/entrypoint.sh /usr/local/bin/daemun-entrypoint
RUN chmod 0755 /usr/local/bin/daemun-entrypoint

USER daemun
ENV DAEMUN_DATA_DIR=/var/lib/daemun \
    SHELL=/bin/sh
VOLUME ["/var/lib/daemun", "/srv/sftp"]
EXPOSE 2222 8022
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["daemun", "status"]
ENTRYPOINT ["tini", "--", "daemun-entrypoint"]
CMD ["run"]
