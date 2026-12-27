# Ip-Sync

IPSync is a tool for synchronizing your public IP address with a DNS A record on AWS Route 53 or Cloudflare. It ensures that the DNS record for your domain always reflects your current external IP, checking for changes and updating as necessary.

## Features

- Monitors your public IP and compares it to the current DNS record.
- Updates AWS Route 53 or Cloudflare A records automatically when the IP changes.
- Each domain entry uses exactly one provider.
- Configurable polling intervals and DNS TTL values.
- Reads the public IPv4 from a UniFi console when an API key is set.
  Otherwise it asks the LAN gateway over UPnP, and if that lookup fails it
  uses an HTTPS public-IP service.

## Prerequisites

- An AWS Route 53 hosted zone or a Cloudflare zone, and a domain configured.
- Outbound HTTPS, used for DNS updates and, when UPnP cannot report a public
  IPv4, for the fallback address lookup.

## Installation

```bash
cargo build:release
sudo cargo install:system
```

`install:system` builds a release binary and installs it to `/usr/local/bin/ipsync`.
Cargo is installed via rustup in `~/.cargo/bin`, so `sudo` must be able to find it:

```bash
sudo env "PATH=$PATH" cargo install:system
```

Todo: systemd services, package builder.
