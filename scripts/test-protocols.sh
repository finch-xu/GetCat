#!/usr/bin/env bash
set -euo pipefail

# On-demand manual functional test runner for multi-protocol support
# Usage: ./scripts/test-protocols.sh [all|grpc|graphql|socketio|mqtt]

TARGET="${1:-all}"

case "$TARGET" in
  all)
    FILTER=""
    ;;
  grpc)
    FILTER="functional_grpc"
    ;;
  graphql)
    FILTER="functional_graphql"
    ;;
  socketio)
    FILTER="functional_socketio"
    ;;
  mqtt)
    FILTER="functional_mqtt"
    ;;
  *)
    echo "Usage: $0 [all|grpc|graphql|socketio|mqtt]" >&2
    exit 1
    ;;
esac

echo "Running manual protocol functional tests (target: $TARGET)..."
if [ -n "$FILTER" ]; then
  cargo test -p getcat-core --test protocol_functional "$FILTER" -- --ignored --nocapture
else
  cargo test -p getcat-core --test protocol_functional -- --ignored --nocapture
fi
