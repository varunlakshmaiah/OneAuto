# Security policy

## Supported versions

| Version | Supported |
|---|---|
| 0.12.x | Yes |
| older | No; update to the latest release |

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub's private vulnerability reporting: on the repository's
**Security** tab, choose **Report a vulnerability**. Do not open a public issue for a vulnerability.

Include the version (Settings › System › About), whether it is the car or dev image, the steps to reproduce, and the
impact you expect. You should get a first answer within 14 days. Fixes are released as a new version and an
over-the-air update, and the report is credited unless you ask otherwise.

## Scope

In scope, in particular:

- **Over-the-air updates:** bundle signing and verification, the root update helper, downgrade and rollback
  protection (`crates/oneauto-update`, `docs/design/ota-design.md`).
- **CAN and OBD-II:** anything that lets OneAuto or an attacker transmit on a vehicle bus or send diagnostic requests
  beyond what is configured (`crates/oneauto-can`, `crates/oneauto-obd`).
- **Wi-Fi:** the hotspot for wireless Android Auto, joining networks, DHCP, DNS, SNTP and the firewall
  (`crates/aa-wireless`, `crates/oneauto-net`).
- **Bluetooth:** pairing, RFCOMM, HFP, A2DP and AVRCP.
- **Untrusted input:** USB drives, media files, map files, radio signals and phones, and the privilege boundaries of
  the restricted helper processes and root scripts in the image.

Out of scope: the publicly available Desktop Head Unit certificate pair (it is public by design and is not a
security boundary), attacks that need physical access to the SD card, and the dev image's intended remote access.

Earlier security reviews and the status of their findings are in [docs/security/](docs/security/).
