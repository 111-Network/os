# The small companion: python on alpine, no root, no shell service. The channel runs on it; so does whoever attacks.
ARG BASE
FROM ${BASE}
RUN --mount=type=secret,id=ca set -eu; \
  if [ -s /run/secrets/ca ]; then SSL_CERT_FILE=/run/secrets/ca; export SSL_CERT_FILE; fi; \
  apk add --no-cache python3 >/dev/null
USER 65534:65534
