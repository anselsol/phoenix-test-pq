# One image, one binary (pq-degod). Compose runs it twice: `mm` and `swap-ui`.
# Keys are NOT in the image: mount them read-only at /app/keys at runtime.

FROM rust:1-bookworm AS build
WORKDIR /src
# Cache the (slow) git dependency build: compile deps against a stub main first.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs \
 && cargo build --release --locked \
 && rm -rf src target/release/deps/pq_degod* target/release/pq-degod target/release/.fingerprint/pq-degod-*
COPY src ./src
COPY ui ./ui
# COPY keeps old mtimes; touch so cargo rebuilds over the stub.
RUN touch src/*.rs && cargo build --release --locked && ./target/release/pq-degod 2>&1 | grep -q usage

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 10001 --no-create-home --shell /usr/sbin/nologin pq
COPY --from=build /src/target/release/pq-degod /usr/local/bin/pq-degod
WORKDIR /app
USER pq
ENTRYPOINT ["pq-degod"]
