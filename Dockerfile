
FROM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends libopus-dev pkg-config cmake && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY static ./static
RUN cargo build --release --locked --bin skylight

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
        xvfb openbox xterm xauth x11-xserver-utils fonts-dejavu-core \
        pulseaudio pulseaudio-utils libopus0 passwd ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/skylight /usr/local/bin/skylight
VOLUME /var/lib/skylight
EXPOSE 8443
CMD ["sh", "-c", "skylight user add ${SKYLIGHT_USER:-demo} && exec skylight serve --bind 0.0.0.0:8443"]
