# ADR 0009: The head-unit certificate

Status: accepted. Rulings: D12.

## Context

A phone only talks to a head unit that presents a certificate it accepts.

## Decision

Images built by the maintainer contain the publicly available Desktop Head Unit certificate pair, supplied at build
time from the git-ignored `secrets/` directory. The repository itself contains no head-unit key: the fixtures under
`crates/aa-session/tests/fixtures/` are throwaway test keys. The release tool refuses any other private key in a
bundle.

## Consequences

The pair is public, so it authenticates nothing; it must not be treated as a security boundary. Google can stop
accepting it at any time, and then every unit stops working until a replacement is found.
