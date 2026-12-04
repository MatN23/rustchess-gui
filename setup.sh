#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENGINE_DIR="$ROOT/backend/engine"

if [[ ! -d "$ENGINE_DIR/.git" ]]; then
  git clone https://github.com/MatN23/RustChessEngine.git "$ENGINE_DIR"
else
  echo "Engine checkout already exists: $ENGINE_DIR"
fi

(
  cd "$ENGINE_DIR"
  cargo build --release --no-default-features --bin chess_uci
)

echo
echo "Engine built at: $ENGINE_DIR/target/release/chess_uci"
echo "Start backend: cd '$ROOT/backend' && cargo run --release"
echo "Start frontend: cd '$ROOT/frontend' && npm install && npm run dev"