## Decisions

Store the owner as optional source metadata so old ledgers and clients still work. Pass it along both submission transports and through the existing runner start request. Stamp it on service containers, not on shared resources or cleanup selectors. A client-supplied name proves nothing on the LAN; the mgr-to-mgr RPC peer key is a separate authenticated identity.
