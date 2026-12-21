# Latest Rust builder; slim runtime. Build: docker build -t 9router-rs .
FROM rust:latest AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked && cp target/release/9router-rs /9router-rs

FROM debian:stable-slim
RUN useradd --system --create-home router
COPY --from=build /9router-rs /usr/local/bin/9router-rs
USER router
ENV ROUTER_HOST=0.0.0.0 ROUTER_PORT=20128 ROUTER_DATA_DIR=/home/router/data
EXPOSE 20128
ENTRYPOINT ["9router-rs"]
CMD ["serve"]
