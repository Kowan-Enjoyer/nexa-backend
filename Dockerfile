# syntax=docker/dockerfile:1

# Build and runtime use the same Debian release (trixie) so the binary's glibc
# matches at startup.
FROM rust:1.100.1-trixie AS builder
WORKDIR /app

# Build dependencies first against a placeholder crate, so code changes don't
# recompile them. rust-toolchain.toml is not copied: this image already has
# the pinned Rust version, and the file would make rustup download extras.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo 'fn main() {}' > src/main.rs \
    && touch src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY src ./src
COPY migrations ./migrations
# COPY keeps the files' original timestamps; touch them so cargo rebuilds.
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

FROM debian:trixie-slim
# ca-certificates: TLS to the database. qpdf: needed by the Merge PDF tool.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates qpdf \
    && rm -rf /var/lib/apt/lists/*
RUN useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin nexa
COPY --from=builder /app/target/release/nexa-backend /usr/local/bin/nexa-backend
USER nexa
ENV HOST=0.0.0.0 \
    PORT=8080 \
    LOG_FORMAT=json \
    RUST_LOG=info
EXPOSE 8080
CMD ["nexa-backend"]
