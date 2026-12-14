FROM rust:1-bookworm AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY public ./public
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
COPY --from=build /app/target/release/sloy /usr/local/bin/sloy
USER 65534:65534
EXPOSE 8080
CMD ["sloy"]
