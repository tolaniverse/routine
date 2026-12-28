FROM rust:1-bookworm AS compiler
COPY --from=language Cargo.toml Cargo.lock /language/
COPY --from=language runtime /language/runtime
COPY --from=language src /language/src
RUN cargo install --path /language --locked --root /opt/routine
WORKDIR /project
COPY controller controller
COPY agent agent
RUN /opt/routine/bin/routine build controller/main.rn && /opt/routine/bin/routine build agent/main.rn
FROM docker:27-dind AS engine
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends libcurl4 ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=engine /usr/local/bin/docker /usr/local/bin/docker
COPY --from=compiler /project/build/controller_main /usr/local/bin/controller
COPY --from=compiler /project/build/agent_main /usr/local/bin/agent
WORKDIR /app
COPY dashboard.html font.css ./
COPY --from=language site/assets/pixels.js ./
