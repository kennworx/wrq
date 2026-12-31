## Decisions

Use the existing pinned split Rust emitter with no server output. Number operation IDs because the emitter sorts them by ID and irpc dispatches by position. Freeze those positions once published under an ALPN. Use the generated wire types on both sides of a postcard byte exchange to test the protocol without a network.

[The draft contract rules](../../../mdbook/reference/peer-contract.md) specify disclosure, separate archive transfer and the offer state machine. Transport authentication and enforcement are follow-up work, not part of the draft.
