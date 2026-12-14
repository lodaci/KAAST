# Server delle stanze di KAAST. Compilato in un'immagine Rust e copiato in una minima.
#   docker build -f deploy/signal.Dockerfile -t kaast-signal .
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p kaast-signal

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/kaast-signal /usr/local/bin/kaast-signal
ENV KAAST_SIGNAL_ADDR=0.0.0.0:8787
EXPOSE 8787
ENTRYPOINT ["/usr/local/bin/kaast-signal"]
