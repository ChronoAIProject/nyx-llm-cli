FROM python:3.12-slim

RUN apt-get update \
    && apt-get install --yes --no-install-recommends bash ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 tester
WORKDIR /app
COPY nyx-llm ./nyx-llm
COPY nyx_llm/ ./nyx_llm/
COPY tests/ ./tests/
ENV PYTHONDONTWRITEBYTECODE=1
USER tester
CMD ["sh", "tests/docker-smoke.sh"]
