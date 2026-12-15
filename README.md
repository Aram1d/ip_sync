# Ip-Sync

IPSync is a tool for synchronizing your public IP address with a DNS A record on AWS Route 53 or Cloudflare. It ensures that the DNS record for your domain always reflects your current external IP, checking for changes and updating as necessary.

## Features

- Monitors your public IP and compares it to the current DNS record.
- Updates AWS Route 53 or Cloudflare A records automatically when the IP changes.
- Each domain entry uses exactly one provider.
- Configurable polling intervals and DNS TTL values.

## Prerequisites

- An AWS Route 53 hosted zone or a Cloudflare zone, and a domain configured.
- Required utilities installed: dig and upnpc.
- `dig` and `upnpc` utilities for IP resolution

## Installation

Todo: systemd services, package builder.
