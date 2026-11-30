#!/bin/sh
# Regenerate assets/picker.png and assets/results.png from the real TUI.
#
# Builds a demo tree of fake projects under /tmp/kamikaze-demo, drives the
# release binary in tmux, captures each screen with colours, renders it as a
# terminal window (Catppuccin Frappé) and screenshots it with headless Chrome.
#
# Needs: tmux, python3, and chrome-headless (~/.local/bin) or CHROME=<binary>.
# Usage: make screenshots
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DEMO=/tmp/kamikaze-demo
WORK=$(mktemp -d)
BIN="$ROOT/target/release/kamikaze"
CHROME=${CHROME:-chrome-headless}
COLS=120
ROWS=28

cargo build --release --manifest-path "$ROOT/Cargo.toml" -q

# Demo tree: one project per category, sizes and ages chosen so the screen
# shows sizes, (recommend) and (locked) rows.
rm -rf "$DEMO"
mkdir -p "$DEMO"
cd "$DEMO"
blob() { mkdir -p "$(dirname "$1")"; head -c "$2" /dev/zero > "$1"; }
age() { stamp=$1; shift; touch -t "$stamp" "$@"; }

mkdir -p webshop/app
echo '{"dependencies":{"next":"15.0.0"}}' > webshop/package.json
touch webshop/pnpm-lock.yaml
blob webshop/node_modules/next/dist.bin 150000000
blob webshop/node_modules/react/index.bin 40000000
blob webshop/.next/cache/webpack.bin 90000000
age 202610150000 webshop/node_modules webshop/node_modules/next webshop/node_modules/react webshop/.next webshop/.next/cache

mkdir -p api-gateway/src
echo '{"dependencies":{"@nestjs/core":"10"}}' > api-gateway/package.json
echo '{}' > api-gateway/nest-cli.json
touch api-gateway/yarn.lock
blob api-gateway/node_modules/@nestjs/core.bin 120000000
blob api-gateway/dist/main.js 6000000
age 202611270000 api-gateway/node_modules api-gateway/node_modules/@nestjs api-gateway/dist

mkdir -p blog
touch blog/artisan blog/composer.lock blog/package-lock.json
echo '{}' > blog/composer.json
echo '{}' > blog/package.json
blob blog/vendor/laravel/framework.bin 55000000
blob blog/node_modules/vite/vite.bin 70000000
blob blog/storage/framework/views/compiled.php 2000000
age 202609200000 blog/vendor blog/vendor/laravel blog/node_modules blog/node_modules/vite blog/storage/framework/views

mkdir -p engine
printf '[package]\nname="engine"\n' > engine/Cargo.toml
blob engine/target/debug/engine 260000000
blob engine/target/release/engine 90000000
echo '{}' > engine/target/.rustc_info.json
age 202611180000 engine/target engine/target/release engine/target/debug

mkdir -p old-cli
printf '[package]\nname="old-cli"\n' > old-cli/Cargo.toml
blob old-cli/target/debug/old-cli 110000000
echo '{}' > old-cli/target/.rustc_info.json
age 202608010000 old-cli/target old-cli/target/debug

mkdir -p landing
echo '{}' > landing/package.json
blob landing/node_modules/tailwindcss/lib.bin 35000000
age 202611250000 landing/node_modules landing/node_modules/tailwindcss

mkdir -p notebook
echo '[project]' > notebook/pyproject.toml
touch notebook/uv.lock
mkdir -p notebook/.venv
echo 'home = /usr/bin' > notebook/.venv/pyvenv.cfg
blob notebook/.venv/lib/site-packages.bin 45000000
age 202610010000 notebook/.venv notebook/.venv/lib
blob notebook/app/__pycache__/main.cpython-312.pyc 900000
blob notebook/app/models/__pycache__/user.cpython-312.pyc 700000
blob notebook/tests/__pycache__/test_app.cpython-312-pytest-8.pyc 600000
age 202610010000 notebook/app/__pycache__ notebook/app/models/__pycache__ notebook/tests/__pycache__

mkdir -p gateway/vendor/github.com
echo 'module gateway' > gateway/go.mod
touch gateway/go.sum
echo '# github.com/x/y v1.0.0' > gateway/vendor/modules.txt
blob gateway/vendor/github.com/deps.bin 30000000
age 202610200000 gateway/vendor gateway/vendor/github.com

mkdir -p pocket-app
echo 'name: pocket_app' > pocket-app/pubspec.yaml
touch pocket-app/pubspec.lock
blob pocket-app/build/app/outputs.bin 80000000
blob pocket-app/.dart_tool/package_config.bin 3000000
age 202611010000 pocket-app/build pocket-app/build/app pocket-app/.dart_tool

mkdir -p billing
echo '<project/>' > billing/pom.xml
blob billing/target/classes/app.bin 25000000
age 202611050000 billing/target billing/target/classes

mkdir -p ios-client
echo "platform :ios" > ios-client/Podfile
touch ios-client/Podfile.lock
blob ios-client/Pods/Alamofire/lib.bin 35000000
age 202610250000 ios-client/Pods ios-client/Pods/Alamofire

mkdir -p orders-api
echo '<Project/>' > orders-api/OrdersApi.csproj
echo '{}' > orders-api/packages.lock.json
blob orders-api/obj/project.assets.bin 20000000
blob orders-api/bin/Debug/OrdersApi.bin 15000000
age 202610280000 orders-api/obj orders-api/bin orders-api/bin/Debug

# Drive the TUI. An explicit PATH skips the first-run folder screen.
tmux kill-session -t kamikaze-shot 2>/dev/null || true
tmux new-session -d -s kamikaze-shot -x $COLS -y $ROWS "$BIN $DEMO"
sleep 1
tmux capture-pane -ept kamikaze-shot > "$WORK/picker.ans"
tmux send-keys -t kamikaze-shot Enter
sleep 2
tmux send-keys -t kamikaze-shot r
sleep 0.3
tmux send-keys -t kamikaze-shot j
sleep 0.3
tmux capture-pane -ept kamikaze-shot > "$WORK/results.ans"
tmux send-keys -t kamikaze-shot q
tmux kill-session -t kamikaze-shot 2>/dev/null || true

for shot in picker results; do
  python3 "$ROOT/scripts/render_terminal.py" "$WORK/$shot.ans" "$WORK/$shot.html" kamikaze
  "$CHROME" --headless=new --screenshot="$ROOT/assets/$shot.png" --window-size=1130,$((ROWS * 19 + 125)) \
    --force-device-scale-factor=2 --hide-scrollbars "file://$WORK/$shot.html" 2>/dev/null
  echo "wrote assets/$shot.png"
done

rm -rf "$DEMO" "$WORK"
