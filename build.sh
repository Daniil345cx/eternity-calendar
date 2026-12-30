#!/bin/sh
set -eu

cd "$(dirname "$0")"

if ! command -v esbuild >/dev/null 2>&1; then
  printf '%s\n' 'Ошибка: установите esbuild и повторите сборку.' >&2
  exit 1
fi

mkdir -p web/dist
esbuild web/app.js --bundle --minify --outfile=web/dist/app.min.js
esbuild web/dialog.css --minify --outfile=web/dist/dialog.min.css
esbuild web/style.css --minify --outfile=web/dist/style.min.css
sed -e 's|/dialog\.css|/dialog.min.css|g' \
    -e 's|/style\.css|/style.min.css|g' web/index.html > web/dist/index.html
cat > web/dist/javascript.html <<'EOF'
<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8">
    <title>JavaScript license information</title>
  </head>
  <body>
    <h1>JavaScript license information</h1>
    <table id="jslicense-labels1">
      <tr>
        <td><a href="/app.min.js">app.min.js</a></td>
        <td><a href="https://www.gnu.org/licenses/agpl-3.0.html">GNU-AGPL-3.0-only</a></td>
        <td><a href="/app.js">app.js (includes interpolation.js)</a></td>
      </tr>
    </table>
  </body>
</html>
EOF
cargo build --release --locked

printf '%s\n' 'Сборка завершена. Запуск: ./target/release/eternity-calendar'
