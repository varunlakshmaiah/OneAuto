# ADR 0001: Own Android Auto stack in Rust

Status: accepted. Rulings: R2–R7.

## Context

OneAuto needs a head unit that boots in seconds on a Raspberry Pi 4 and keeps video smooth. Existing open-source
head units (aasdk-based C++ stacks, LIVI) bring large runtimes, a compositor or a desktop stack with them.

## Decision

Implement the Android Auto protocol (USB AOAP and wireless, TLS, protobuf channels) in Rust, in the `aa-*` crates,
and draw the UI with Slint directly on KMS. The wire format is described in our own words in `docs/protocol/`; the
`.proto` files follow the field numbers that wire compatibility requires. LIVI and aasdk were used as references for
behaviour and as a source of test vectors (see `NOTICE`); no code was copied.

## Consequences

One static binary with no compositor and no X or Wayland; the protocol is testable on a desk against a fake phone.
The cost is owning every protocol quirk ourselves; `docs/protocol/checked-values.md` records the values that were
cross-checked against the references.
