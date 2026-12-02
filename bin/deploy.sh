#!/usr/bin/env bash
# Builds the Linux binary + Vite assets locally, ships them to the server and regenerates
# the static site. Nothing is compiled on the server (1 GB RAM). A change of templates or
# asset hashes makes f1gen do a full rebuild into a new release and swap it in atomically.
set -euo pipefail

HOST="${DEPLOY_HOST:-markuska}"
GEN_DIR="/var/www/f1/gen"
TARGET="x86_64-unknown-linux-gnu"
GLIBC="2.39"
URL="https://f1.markuska.cz"

cd "$(dirname "$0")/.."

# shellcheck disable=SC1091
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"

echo "→ cargo test"
cargo test --quiet

echo "→ cargo zigbuild --release ($TARGET.$GLIBC)"
cargo zigbuild --release --target "$TARGET.$GLIBC"
BINARY="target/$TARGET/release/f1gen"
[ -f "$BINARY" ] || { echo "Binárka $BINARY sa nenašla"; exit 1; }

echo "→ npm run build"
npm run build

echo "→ rsync na $HOST (staging /tmp/f1gen-deploy)"
STAGE="/tmp/f1gen-deploy"
ssh "$HOST" "mkdir -p $STAGE/public"
rsync -az "$BINARY" "$HOST:$STAGE/f1gen"
rsync -az --delete --exclude index.php --exclude .htaccess www/ "$HOST:$STAGE/public/"

echo "→ inštalácia + generovanie"
ssh "$HOST" "set -e
    sudo rsync -a --delete --chown=f1:f1 $STAGE/public/ $GEN_DIR/public/
    sudo install -o f1 -g f1 -m 755 $STAGE/f1gen $GEN_DIR/f1gen.new
    sudo mv $GEN_DIR/f1gen.new $GEN_DIR/f1gen
    sudo -u f1 $GEN_DIR/f1gen --config $GEN_DIR/f1gen.env --no-sync"

echo "→ smoke test"
for path in / /standings /seasons; do
    code=$(curl -s -o /dev/null -w '%{http_code}' "$URL$path")
    [ "$code" = 200 ] || { echo "$path vrátil $code"; exit 1; }
done
code=$(curl -s -o /dev/null -w '%{http_code}' "$URL/neexistuje")
[ "$code" = 404 ] || { echo "/neexistuje vrátil $code (čakal som 404)"; exit 1; }
echo "OK: $URL"
