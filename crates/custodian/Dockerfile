# Built in CI (GitHub Actions) and pulled by dokku as an image; the host never
# compiles. Context: repo root.
# Toolchain and base images pinned by digest; .github/workflows/release-candidate.yml
# tests with the same rust version and fails if the two disagree.
FROM rust:1.93.1-bookworm@sha256:7c4ae649a84014c467d79319bbf17ce2632ae8b8be123ac2fb2ea5be46823f31 AS builder
# This stage carries the pinned toolchain (the release checks read the line
# above) plus cargo-chef.
RUN cargo install cargo-chef --locked --version "^0.1"
WORKDIR /build

# The dependency graph, distilled: it changes only with the manifests and
# the lockfile, never with a source edit.
FROM builder AS planner
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo chef prepare --recipe-path recipe.json

# Dependencies compile in their own layer, the same in all four service
# images, so a source change rebuilds only this workspace's crates.
FROM builder AS build
COPY --from=planner /build/recipe.json recipe.json
RUN cargo chef cook --release --locked -p custodian -p judge -p indexer -p relay --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# Only this crate's binary; other workspace members are built on their own.
RUN cargo build --release --locked -p custodian

FROM debian:bookworm-slim@sha256:99c0b25c46d0214d5a2091092e7908907dcaecd6a962cde0ac700acee222b6f3
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /build/target/release/custodian /app/custodian
RUN mkdir -p /data
ENV PAY_PORT=5000 DATABASE_PATH=/data/custodian.db PAY_DATA_DIR=/data
EXPOSE 5000
CMD ["/app/custodian"]
