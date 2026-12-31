#!/usr/bin/env bash
set -euo pipefail

image=localhost/media-proxy:ci
buildah build --layers --target verify .
buildah build --layers -t "$image" .

# Use only fixture configuration. An unsigned request must fail before storage.
container=$(podman run --detach --read-only --cap-drop=all \
  -p 127.0.0.1::8080 \
  -e PUBLIC_HOST=media.example.com \
  -e SIGNING_KEYS=test:AAECAwQFBgcICQoLDA0ODw== \
  -e BUCKET_ALIASES=photos:example-private-photos \
  "$image")
trap 'podman rm -f -t 0 "$container" >/dev/null' EXIT

address=$(podman port "$container" 8080/tcp)
response=$(curl --silent --show-error --http2-prior-knowledge \
  --retry 3 --retry-connrefused --max-time 5 \
  --header 'Host: media.example.com' --output /dev/null --write-out '%{http_version} %{http_code}' \
  "http://$address/photos/cGhvdG8uanBn/raw")
if [[ "$response" != '2 403' ]]; then
  echo "Expected HTTP/2 403, got $response" >&2
  exit 1
fi

podman kill --signal TERM "$container" >/dev/null
status=$(timeout 10s podman wait "$container")
if [[ "$status" != 0 ]]; then
  echo "Expected a clean SIGTERM exit, got $status" >&2
  exit 1
fi
