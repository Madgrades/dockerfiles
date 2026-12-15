# The stack's own tools, madgrades-stack (src/main.rs): the deployer and the
# route tuner. Its runtime has the Docker CLI with the compose plugin, git,
# iproute2 and curl (failed deploys' alerts), the commands they drive.

FROM rust:1.100.1-alpine@sha256:18f976945a72e7862f00f6aa3b3c96e4abb0db4316dbb098498b0eb1b936c915 AS base
WORKDIR /src
COPY rust-toolchain.toml Cargo.toml Cargo.lock clippy.toml ./
COPY src ./src

# CI builds this stage on every PR, from the same files the build gets.
# The prune's tests run git (src/prune.rs).
FROM base AS check
# hadolint ignore=DL3018
RUN apk add --no-cache git \
 && rustup component add clippy rustfmt \
 && cargo fmt --check \
 && cargo clippy --locked --all-targets -- -D warnings \
 && cargo test --locked

FROM base AS build
RUN cargo build --locked --release

FROM docker:29.10-cli@sha256:7033d6e9290fd5ef08d3844decb87257ec87670a62865d5be57f8fa10bbb3a08
# The versions come with the pinned base image's Alpine release.
# hadolint ignore=DL3018
RUN apk add --no-cache ca-certificates curl git iproute2
COPY --from=build /src/target/release/madgrades-stack /usr/local/bin/madgrades-stack
# It runs as root: the deployer talks to the Docker socket and runs git as
# the checkout's owner, and the route tuner changes the host's routes.
ENTRYPOINT ["madgrades-stack"]
