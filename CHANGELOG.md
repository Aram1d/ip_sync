# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Install `ipsync` to `/usr/local/sbin/ipsync` with `install-system.sh`.
  `cargo install` cannot target `sbin`.

## [0.3.1] - 2026-12-27

### Added

- Print the crate version on the startup welcome line.
- Add Cargo aliases `build:release` and `install:system`.
- When no UniFi API key is set and UPnP cannot report a public IPv4, read
  the address from `https://api.ipify.org`. Private and CGNAT addresses are
  rejected so they are not written to DNS.

### Changed

- Upgrade `igd-next` to 0.18.0 so UPnP discovery accepts IPv6 `LOCATION`
  URLs and keeps searching after an unreadable SSDP reply.
- Update the other dependencies to their latest compatible versions,
  including `reqwest` 0.13, `validator` 0.21, `hickory-resolver`, `clap`,
  `tokio`, and the AWS SDK crates.

## [0.3.0] - 2026-12-27

### Added

- Update Cloudflare A records with the same compare-then-upsert flow as Route 53.
  Each `[[dns]]` entry sets exactly one of `[dns.aws]` or `[dns.cloudflare]`.
- Optionally read the WAN address from a UniFi console at `192.168.1.1`.
  Set `general.unifi_api_key` and pin the console certificate with
  `general.unifi_cert_sha256`. When the key is unset, the public IP still
  comes from UPnP.

## [0.2.1]

### Changed

- Updated all dependencies to their latest compatible versions, including
  `hickory-resolver`, `igd-next`, `toml`, `validator`, `colored`, and the
  AWS SDK crates.

## [0.2.0]

### Added

- Support for synchronizing multiple domains in a single configuration.

## [0.1.0]

### Added

- Initial release.
- Monitor the host's public IP address and compare it to the current DNS record.
- Automatically update AWS Route 53 DNS records when the public IP changes.
- Configurable polling interval and DNS record TTL.
