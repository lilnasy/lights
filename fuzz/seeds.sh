#!/bin/bash
# Seed corpus for one fuzz target, built from the test vectors the crates
# already use (pyhap, tinytuya, pywizlight shapes, the example home), in
# that target's input format (see the comment at the top of each target).
#
#   fuzz/seeds.sh <target> <dir>    # run from the repo root; needs jq
set -euo pipefail
target=${1:?usage: fuzz/seeds.sh <target> <dir>}
dir=${2:?usage: fuzz/seeds.sh <target> <dir>}
mkdir -p "$dir"
pyhap=crates/hap-pairing/testdata/pyhap.json
tuya=crates/tuya/src/tinytuya_vectors.json

bin() { printf "$(sed 's/../\\x&/g' <<<"$1")"; }                  # hex -> bytes
hx() { printf '%s' "$1" | od -An -tx1 | tr -d ' \n'; }            # text -> hex
rec() { local n=$((${#1} / 2)); bin "$(printf '%02x%02x' $((n & 255)) $((n >> 8)))$1"; }  # u16 LE length + bytes
p() { jq -r "$1" "$pyhap"; }
t() { jq -r "$1" "$tuya"; }
seed() { cat >"$(mktemp "$dir/seed-XXXXXX")"; }   # one seed file from stdin

wiz=(
  '{"method":"getPilot","env":"pro","result":{"mac":"020000000001","rssi":-62,"src":"udp","state":true,"sceneId":0,"r":255,"g":127,"b":0,"c":0,"w":0,"temp":0,"dimming":13}}'
  '{"method":"syncPilot","env":"pro","params":{"mac":"020000000002","rssi":-71,"src":"hb","state":false,"sceneId":0,"temp":6500,"dimming":100}}'
  '{"method":"registration","env":"pro","result":{"mac":"020000000001","success":true}}'
  '{"method":"firstBeat","env":"pro","params":{"mac":"020000000002"}}'
  '{"method":"getSystemConfig","env":"pro","result":{"mac":"020000000001","moduleName":"ESP01_SHRGB_03","fwVersion":"1.25.0"}}'
  '{"method":"setPilot","env":"pro","result":{"success":true}}'
  '{"method":"setPilot","env":"pro","result":{"success":false}}'
  '{"method":"getModelConfig","env":"pro","error":{"code":-32601,"message":"Method not found"}}'
  '{"method":"syncPilot","params":{"mac":"020000000001","state":true,"schdPsetId":9,"dimming":70}}'
)

case $target in
http)
  printf '\0PUT /characteristics HTTP/1.1\r\nHost: lights._hap._tcp.local\r\nContent-Type: application/hap+json\r\nContent-Length: 13\r\n\r\n{"a":[1,2,3]}' | seed
  printf '\0PUT /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n' | seed
  { printf '\0GET /x HTTP/1.1\r\n'; for i in $(seq 33); do printf 'X-%d: y\r\n' "$i"; done; printf '\r\n'; } | seed
  { printf '\0GET /x HTTP/1.1\r\nX: '; head -c 8200 /dev/zero | tr '\0' a; printf '\r\n\r\n'; } | seed
  { printf '\0PUT /characteristics HTTP/1.1\r\nContent-Length: 65536\r\n\r\n'; head -c 65536 /dev/zero; printf 'PUT /x HTTP/1.1\r\nContent-Length: 65537\r\n\r\n'; } | seed
  printf '\0GET /accessories HTTP/1.1\r\n\r\nGET /characteristics?id=1.2,1.3&ev=1 HTTP/1.1\r\nHost: x\r\n\r\nPOST /pairings HTTP/1.1\r\nContent-Length: 5\r\n\r\nabcde' | seed
  printf '\7\r\n\r\nPOST /identify HTTP/1.1\r\nContent-Length: 0\r\n\r\nGET /x HTTP/1.0\r\nContent-Length: 2\r\ncontent-length: 2\r\n\r\nhi' | seed
  m1=$(p '.pair_verify.exact.steps[0][0]')
  { printf 'zPOST /pair-verify HTTP/1.1\r\nContent-Type: application/pairing+tlv8\r\nContent-Length: %d\r\n\r\n' $((${#m1} / 2)); bin "$m1"; } | seed
  ;;
characteristics)
  printf '0id=2.10,2.11,2.12,2.13,2.14&meta=1&perms=1&type=1&ev=1\n1{"characteristics":[{"aid":2,"iid":10,"ev":true},{"aid":2,"iid":11,"value":50}]}\n0id=2.11\n' | seed
  printf '1{"characteristics":[{"aid":2,"iid":12,"value":120.5},{"aid":2,"iid":13,"value":80}]}\n1{"characteristics":[{"aid":3,"iid":14,"value":370}]}\n1{"characteristics":[{"aid":2,"iid":10,"value":0}]}\n' | seed
  printf '2{"ttl":2500,"pid":7}\n1{"characteristics":[{"aid":2,"iid":10,"value":true}],"pid":7}\n1{"characteristics":[{"aid":1,"iid":2,"value":true},{"aid":2,"iid":2,"value":1}]}\n' | seed
  printf '0id=1.2,1.3,1.4,1.5,1.6,1.7%%2C2.3&meta=1\n1{"characteristics":[{"aid":2,"iid":11,"value":"50"},{"aid":9,"iid":9,"value":1}]}\n' | seed
  ;;
pairings)
  { printf '\0'; for i in 0 1 2 3 4; do rec "$(p ".pairings.sequence[$i].request")"; done; } | seed
  { printf '\1'; rec "$(p '.pairings.sequence[1].request')"; rec "$(p '.pairings.sequence[0].request')"; } | seed
  { printf '\2'; rec "$(p '.pairings.sequence[3].request')"; } | seed
  # Sixteen additions: the last one finds the table full.
  { printf '\0'; for i in $(seq 10 25); do rec "000103$(hx "controller-$i" | sed 's/^/010d/')0320$(printf "%064x" "$i")0b0100"; done; } | seed
  ;;
pair_setup)
  { printf '\0'; for i in 0 1 2; do rec "$(p ".pair_setup.steps[$i][0]")"; done; } | seed
  { printf '\1'; rec "$(p '.pair_setup.steps[1][0]')"; } | seed
  { printf '\2'; rec "$(p '.pair_setup.when_paired[0]')"; } | seed
  ;;
pair_setup_m5)
  { printf '\0'; bin "$(p '.pair_setup.steps[2][0]')"; } | seed
  { printf '\2'; p '.pair_setup.controller_id' | tr -d '\n'; } | seed
  id=$(hx "$(p '.pair_setup.controller_id')")
  { printf '\1'; bin "01$(printf %02x $((${#id} / 2)))${id}0320$(p '.pair_setup.controller_ltpk')0a40$(printf '%0128d' 0)"; } | seed
  ;;
pair_verify)
  { printf '\0'; for i in 0 1; do rec "$(p ".pair_verify.exact.steps[$i][0]")"; done; } | seed
  { printf '\1'; rec "$(p '.pair_verify.exact.steps[1][0]')"; } | seed
  id=$(p '.pair_verify.exact.controller_id')
  { printf '\3'; rec "$(hx "$id")"; } | seed
  { printf '\3'; rec "$(hx "$(tr 'A-F' 'a-f' <<<"$id")")"; } | seed
  { printf '\3'; rec "$(hx "{$(tr -d '-' <<<"$id")}")"; } | seed
  idx=$(hx "$id")
  { printf '\2'; rec "01$(printf %02x $((${#idx} / 2)))${idx}0a40$(printf '%0128d' 0)"; } | seed
  { printf '\0'; rec "0601010320$(printf '%064d' 0)"; } | seed   # a low-order (all-zero) X25519 key
  ;;
cipher)
  req=$(hx $'GET /accessories HTTP/1.1\r\n\r\n')
  { printf '\1'; bin "$(printf '%02x00' $((${#req} / 2)))$req"; printf '\2'; } | seed
  { printf '\1\x10\0'; printf 'PUT /characteristics HTTP/1.1\r'; printf '\0\5abcde\2\3\x40\0'; head -c 64 /dev/zero; } | seed
  { printf '\1\0\4'; head -c 1024 /dev/zero; printf '\1\1\4'; head -c 1025 /dev/zero; printf '\2'; } | seed
  ;;
wiz_datagram)
  for json in "${wiz[@]}"; do printf '%s' "$json" | seed; done
  ;;
wiz_fleet)
  { printf '\1\n'; for json in "${wiz[@]}"; do printf '\x0c\x01%s\n' "$json"; done; } | seed
  { printf '\3\n'; printf '\x0b\x05%s\n\x0b\x01%s\n\0\x01%s\n' "${wiz[2]}" "${wiz[0]}" "${wiz[1]}"; } | seed
  ;;
tuya_stream)
  for i in 0 1 2 3; do { printf '\0\0\0'; rec "$(t ".inbound[$i].frame")"; } | seed; done
  dps=$(hx '{"dps":{"20":true,"21":"colour","22":500,"23":250,"24":"00f003e803e8"}}')
  head=$(hx '3.5')000000000000000000000000
  { printf '\x05\0\1\x08'; rec "00000000${head}${dps}"; printf '\1\x10'; rec "00000000$dps"; printf '\0'; rec "$(t '.inbound[0].frame')"; } | seed
  { printf '\0\2\1\x04'; rec "00000000$(t '.handshake.remote_nonce')$(printf '%064d' 0)"; } | seed
  # A handshake response with a valid proof: HMAC(key, the wrapper's all-zero nonce).
  if proof=$(head -c 16 /dev/zero | openssl dgst -sha256 -mac HMAC -macopt hexkey:"$(t '.handshake.session_key')" -binary | od -An -tx1 | tr -d ' \n'); then
    { printf '\0\0\1\x04'; rec "00000000$(t '.handshake.remote_nonce')$proof"; } | seed
  fi
  ;;
tuya_discovery)
  { printf '\0'; bin "$(t '.discovery.broadcast.frame')"; } | seed
  { printf '\0'; bin "$(t '.discovery.padded.frame')"; } | seed
  { printf '\1'; printf '{"ip":"192.0.2.10","gwId":"fictionaldevice0000001","version":"3.5"}\0\0'; } | seed
  { printf '\1\0\0\0\0'; printf '{"ip":"192.0.2.11","gwId":"fictionaldevice0000002"}'; } | seed
  ;;
*)
  echo "no seeds for $target" >&2
  exit 1
  ;;
esac
