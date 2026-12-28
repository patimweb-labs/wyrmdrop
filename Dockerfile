FROM docker.io/library/rust:1.100-slim-trixie AS build
# Weniger gleichzeitige Compiler schonen einen kleinen Server.
ARG JOBS=2
ENV CARGO_BUILD_JOBS=$JOBS
RUN apt-get update \
 && apt-get install -y --no-install-recommends cmake g++ make \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --release --locked -p wyrmdrop-server

FROM docker.io/library/debian:trixie-slim
COPY --from=build /app/target/release/wyrmdrop-server /usr/local/bin/wyrmdrop-server
USER 10001:10001
EXPOSE 8080/tcp 8444/udp
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s CMD ["/usr/local/bin/wyrmdrop-server", "gesund"]
ENTRYPOINT ["/usr/local/bin/wyrmdrop-server"]
