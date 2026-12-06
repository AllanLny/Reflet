# Security policy

## Reporting a vulnerability

Use GitHub private vulnerability reporting on this repository. Do not open a
public issue for anything that could expose a user's console, account or
network.

Please avoid attaching:

- PSN tokens, refresh tokens, NPSSO values or account identifiers;
- session logs containing those values, home paths or IP addresses;
- console captures that contain personal data.

Redact them before sharing.

## Scope

Reflet talks to a console on your network and to PSN. Security issues in
pairing, token handling, session authentication, or in the update/release
pipeline are in scope. The reference implementation under `legacy/` is kept
for research and is not covered by release builds.
