#!/bin/sh
# Runs the Store conformance tests against a throwaway MinIO in Docker.
#
#   scripts/test-minio.sh                  start MinIO, run the tests, remove it
#   scripts/test-minio.sh <command...>     run a command against it instead
#
# MinIO no longer publishes `minio/minio` images, so this uses `alpine/minio`, a build of the
# upstream release with the same tag. MINIO_IMAGE overrides it. Its user cannot write to /data.
set -eu

image=${MINIO_IMAGE:-alpine/minio:RELEASE.2025-10-15T17-29-55Z}
export MCP_DOCS_MINIO_ACCESS_KEY=THISISAVERYOBVIOUSTESTUSER
export MCP_DOCS_MINIO_SECRET_KEY=THISISAVERYLONGANDVERYOBVIOUSTESTPASSWORD
export MCP_DOCS_MINIO_BUCKET=mcp-docs-test

container=$(docker run --detach --rm --publish 127.0.0.1::9000 \
    --env MINIO_ROOT_USER="$MCP_DOCS_MINIO_ACCESS_KEY" \
    --env MINIO_ROOT_PASSWORD="$MCP_DOCS_MINIO_SECRET_KEY" \
    "$image" server /tmp/data)
trap 'docker rm --force "$container" >/dev/null' EXIT
trap 'exit 130' INT TERM

port=$(docker port "$container" 9000/tcp | head -n 1)
export MCP_DOCS_MINIO_ENDPOINT="http://$port"

tries=0
until curl --fail --silent --output /dev/null "$MCP_DOCS_MINIO_ENDPOINT/minio/health/ready"; do
    tries=$((tries + 1))
    if [ "$tries" -ge 100 ]; then
        docker logs "$container" >&2
        echo "MinIO did not become ready" >&2
        exit 1
    fi
    sleep 0.2
done
curl --fail --silent --show-error --request PUT \
    --aws-sigv4 aws:amz:us-east-1:s3 \
    --user "$MCP_DOCS_MINIO_ACCESS_KEY:$MCP_DOCS_MINIO_SECRET_KEY" \
    "$MCP_DOCS_MINIO_ENDPOINT/$MCP_DOCS_MINIO_BUCKET"

if [ "$#" -gt 0 ]; then
    "$@"
else
    cargo test -p mcp-docs-core --test store -- --ignored
fi
