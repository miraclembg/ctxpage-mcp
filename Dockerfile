FROM rust:1.85-slim-bookworm AS builder
WORKDIR /app
COPY Cargo.toml ./
COPY src ./src
COPY skills ./skills
RUN cargo build --release --locked 2>/dev/null || cargo build --release

FROM debian:bookworm-slim
RUN useradd --create-home --uid 10001 ctxpage
COPY --from=builder /app/target/release/ctxpage-mcp /usr/local/bin/ctxpage-mcp
USER ctxpage
WORKDIR /home/ctxpage
ENV CTXPAGE_DIR=/home/ctxpage/.ctxpage
LABEL io.modelcontextprotocol.server.name="io.github.miraclembg/ctxpage-mcp"
ENTRYPOINT ["ctxpage-mcp"]
