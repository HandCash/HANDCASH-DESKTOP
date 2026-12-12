# Security Policy

HandCash Desktop is a self-custodial wallet. We take security reports covering vault custody, key handling, BRC-100 bridge permissions, BEEF/SPV verification, transaction signing, and native host shells seriously.

## Supported Versions

| Version / Branch | Supported |
| --- | --- |
| Latest release (`master`) | Yes |
| Active Rust desktop branch (`rust`) | Yes |
| Older releases | No |

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues, discussions, or pull requests.**

Report vulnerabilities privately by emailing **security@handcash.io**.

To help us triage and fix the issue quickly, please include:

- Affected version, platform, and commit hash (if known)
- Component or file path (for example, vault custody, BRC-100 bridge, BEEF verification, or native shell)
- Clear reproduction steps or a minimal proof of concept
- Assessment of potential impact and any suggested remediation

## What to Expect

- **Acknowledgement:** We aim to acknowledge receipt within 3 business days.
- **Coordination:** We will keep you updated as we investigate, prepare a fix, and plan a release.
- **Disclosure:** Please give us a reasonable window to ship a fix before public disclosure. Credit will be given in release notes or advisories if you would like to be named.

## Scope Notes

- Only test against your own wallets, keys, and local instances.
- Never include live seed phrases, private keys, or unencrypted vault files in a report.

## Security Contributors & Acknowledgements

We gratefully acknowledge security researchers and contributors who help strengthen HandCash Desktop:

- **[BMX-Casey94](https://github.com/BMX-Casey94)** — Honourable mention and sincere thanks for their comprehensive independent Rust security audit ([`HC-Rust-Audit`](https://github.com/BMX-Casey94/HC-Rust-Audit)), whose findings directly guided hardening across the native Rust workspace.
