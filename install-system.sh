#!/bin/sh
set -eu

cd "$(dirname "$0")"
cargo build --release --locked
install -d /usr/local/sbin
install -m 755 target/release/ipsync /usr/local/sbin/ipsync
rm -f /usr/local/bin/ipsync
echo "Installed /usr/local/sbin/ipsync"
