#!/bin/sh
set -eu
cd -- "$(dirname -- "$0")"
exec ./slrusted --offline --bind 127.0.0.1 --config slrusted.toml -appdatapath AppData "$@"
