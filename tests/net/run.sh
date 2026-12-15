#!/usr/bin/env bash
# net.fetch against a local server, plus one real HTTPS site (needs internet).
# Needs python3 and openssl. Run from the repo root after `cargo build`.
set -euo pipefail
routine=target/debug/routine
tmp=$(mktemp -d)
trap 'kill $server 2>/dev/null || true; rm -rf "$tmp"' EXIT

openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=localhost \
    -keyout "$tmp/key.pem" -out "$tmp/cert.pem" 2>/dev/null
python3 tests/net/server.py "$tmp/cert.pem" "$tmp/key.pem" "$tmp/ports" &
server=$!
for _ in $(seq 100); do [ -s "$tmp/ports" ] && break; sleep 0.1; done
read -r http https < "$tmp/ports"

fetch=$($routine build tests/net/fetch.rn)
stop=$($routine build tests/net/stop.rn)
tls=$($routine build tests/net/tls.rn)
failed=0
check() { # name, expected pattern, actual
    if [[ $3 == $2 ]]; then echo "  $1: ok"; else echo "  $1: FAIL, got: $3"; failed=1; fi
}

base=http://127.0.0.1:$http
check "body"            "ok path /ok"                  "$($fetch $base/ok)"
check "no path"         "ok path /"                    "$($fetch $base)"
check "query only"      "ok path /?a=1"                "$($fetch "$base?a=1")"
check "404"             "error: *answered HTTP 404"    "$($fetch $base/missing)"
check "redirect"        "error: *HTTP 302 (redirects are not followed)" "$($fetch $base/moved)"
check "proxy ignored"   "ok path /ok"                  "$(http_proxy=http://127.0.0.1:1 $fetch $base/ok)"
check "untrusted cert"  "error: cannot fetch *"        "$($fetch https://127.0.0.1:$https/ok)"
start=$(date +%s)
check "stopped"         "quick won"                    "$($stop $base/slow)"
took=$(($(date +%s) - start))
if [ $took -le 5 ]; then echo "  stopped in time: ok (${took}s)"; else echo "  stopped in time: FAIL (${took}s)"; failed=1; fi
check "real https"      "ok *User-agent*"              "$($fetch https://github.com/robots.txt)"
bad=$($tls 127.0.0.1 $https)
check "tls: refused by hand"  "by hand: cannot connect to *certificate*" "$(sed -n 1p <<< "$bad")"
check "tls: refused in http"  "http: request to * failed: *certificate*" "$(sed -n 2p <<< "$bad")"
check "tls: insecure opt-in"  "insecure: 200"          "$(sed -n 3p <<< "$bad")"
check "tls: real site"        "by hand: HTTP/1.* *"    "$($tls github.com 443 | sed -n 1p)"
exit $failed
