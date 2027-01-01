FROM rust:1-bookworm AS builder
WORKDIR /app

# Cache dependencies before copying full source
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs
RUN cargo build --release --locked && rm -rf src

COPY src ./src
COPY static ./static
RUN touch src/main.rs \
    && cargo build --release --locked \
    && strip /app/target/release/passtheaux-server

FROM debian:bookworm-slim
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates; \
    rm -rf /var/lib/apt/lists/*; \
    groupadd --system --gid 10001 passtheaux; \
    useradd --system --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin passtheaux

WORKDIR /app
COPY --from=builder --chmod=0555 /app/target/release/passtheaux-server /usr/local/bin/passtheaux-server

USER 10001:10001
ENV BIND_ADDR=0.0.0.0:8787
EXPOSE 8787
CMD ["passtheaux-server"]