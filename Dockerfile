# syntax=docker/dockerfile:1
#
# Container image for the `undercroft` binary.
#
#   docker build -t undercroft .
#   docker run --rm -p 8080:8080 undercroft
#
# Dependencies are built in their own layer by cargo-chef, so changing only
# workspace code reuses the cached dependency build.

ARG RUST_VERSION=1.100
ARG DEBIAN_RELEASE=trixie

FROM rust:${RUST_VERSION}-slim-${DEBIAN_RELEASE} AS chef
RUN cargo install cargo-chef --locked --version 0.1.78
WORKDIR /app

# Reduce the workspace to a dependency recipe.
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# Build dependencies (cached), then the binary.
FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json -p undercroft
COPY . .
RUN cargo build --release --locked -p undercroft

# Distroless runtime: glibc, CA certificates and nothing else; runs as non-root.
# Keep its Debian release in step with the builder's (trixie is Debian 13).
FROM gcr.io/distroless/cc-debian13:nonroot AS runtime
COPY --from=builder /app/target/release/undercroft /usr/local/bin/undercroft
USER nonroot:nonroot
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/undercroft"]
CMD ["serve", "--listen", "0.0.0.0:8080"]
