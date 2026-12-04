#!/usr/bin/env bash
set -Eeuo pipefail

SECRETS_DIR="${SECRETS_DIR:-/app/storage/secrets}"
DATA_ROOT="${DATA_DIR:-/app/data}"
STORAGE_ROOT="${WA_STORAGE_DIR:-/app/storage}"
TOKEN_FILE="${INTERNAL_TOKEN_FILE:-$SECRETS_DIR/internal_token}"

mkdir -p \
  "$SECRETS_DIR" \
  "$(dirname "$TOKEN_FILE")" \
  "$STORAGE_ROOT/wa_auth" \
  "$STORAGE_ROOT/debug" \
  "$STORAGE_ROOT/debug_detection" \
  "$DATA_ROOT/snapshots" \
  "$DATA_ROOT/tts_cache" \
  "$DATA_ROOT/backups" \
  "$DATA_ROOT/logs" \
  /var/log/supervisor

chmod 700 "$SECRETS_DIR"

if [[ ! -s "$TOKEN_FILE" ]]; then
  openssl rand -hex 48 > "$TOKEN_FILE"
fi
chmod 600 "$TOKEN_FILE"

export DATA_DIR="$DATA_ROOT"
export WA_STORAGE_DIR="$STORAGE_ROOT"
export INTERNAL_TOKEN_FILE="$TOKEN_FILE"

exec "$@"
