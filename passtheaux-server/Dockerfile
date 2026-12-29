FROM rust:1-bookworm AS builder
WORKDIR /app

# Cache dependencies before copying full source
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs
RUN cargo build --release --locked && rm -rf src

COPY src ./src
COPY static ./static
RUN touch src/main.rs && cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/passtheaux-server /usr/local/bin/passtheaux-server

ENV BIND_ADDR=0.0.0.0:8787
EXPOSE 8787
CMD ["passtheaux-server"]