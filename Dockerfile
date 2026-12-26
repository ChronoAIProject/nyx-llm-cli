FROM rust:1.94-bookworm AS deps
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && cargo clean --release -p nyx-llm
FROM deps AS build
COPY src/ src/
RUN cargo build --release --locked --bin nyx-llm

FROM debian:trixie-slim AS base
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl bash tar gzip xz-utils libdbus-1-3 git procps && \
    rm -rf /var/lib/apt/lists/* && useradd -m -u 10001 tester && chmod 0700 /home/tester && install -d -o tester -g tester /workspace
ENV LANG=C.UTF-8 TERM=xterm-256color
WORKDIR /workspace
COPY --from=build /src/target/release/nyx-llm /usr/local/bin/nyx-llm
USER tester

FROM base AS runtime
ENTRYPOINT ["/usr/local/bin/nyx-llm"]

FROM build AS checks
COPY tests/terminal.rs tests/identity_journey.rs tests/vendor_journey.rs tests/
RUN cargo test --release --locked --no-run --message-format=json > /tmp/test-programs.jsonl && \
    mkdir /checks && python3 -c 'import json,shutil; objs=map(json.loads,open("/tmp/test-programs.jsonl")); [shutil.copy(o["executable"],"/checks/"+("unit" if o["target"]["kind"]==["bin"] else o["target"]["name"])) for o in objs if o.get("executable") and o.get("profile",{}).get("test")]'

COPY install.sh ./install.sh
COPY tests/test_install.py tests/test_install.py
COPY packaging/publish.sh packaging/publish.sh
COPY tests/test_publish.py tests/test_publish.py
RUN python3 tests/test_install.py && python3 tests/test_publish.py

FROM base AS offline
COPY --from=checks /checks /checks
ENV NYX_ACCEPTANCE_BIN=/usr/local/bin/nyx-llm
CMD ["/bin/sh","-ec","/checks/unit && /checks/terminal --nocapture && /checks/vendor_journey --skip official_client_request"]

FROM base AS live
COPY tests/live.sh /opt/checks/live.sh
COPY --from=checks /checks/identity_journey /checks/vendor_journey /opt/checks/
CMD ["timeout","20m","sh","/opt/checks/live.sh"]

FROM base AS clients
ENV PATH="/home/tester/.local/bin:${PATH}" NYX_LLM_NO_UPDATE=1
RUN nyx-llm install nyxid && nyx-llm install codex
RUN nyx-llm install claude && nyx-llm install agy

FROM build AS provision
COPY examples/nyxid.rs examples/
COPY examples/nyxid/goal.rs examples/nyxid/
COPY tests/skill-goal.txt tests/
RUN cargo test --release --locked --example nyxid && cargo build --release --locked --example nyxid

FROM clients AS local
COPY --from=provision /src/target/release/examples/nyxid /usr/local/bin/provision
COPY scripts/nyxid-client.sh /opt/nyxid-client.sh
ENTRYPOINT ["timeout", "5m", "sh", "/opt/nyxid-client.sh"]

FROM runtime
