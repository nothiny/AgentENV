# syntax=docker/dockerfile:1.7
ARG TOOLS_IMAGE=ghcr.io/kvcache-ai/agentenv-tools:0.1.1
ARG BASE_IMAGE=debian:bookworm-slim
FROM ${TOOLS_IMAGE} AS tools
FROM ${BASE_IMAGE}
COPY --from=tools --chmod=0755 /agentenv/envd /agentenv/envd
ENTRYPOINT ["/agentenv/envd", "-isnotfc"]
