## Decisions

- Bind the optional listener with the existing listener and start accepting on the first HTTP tick. Both stop with the coordinator. Traefik can select only replay without moving the TLS origin.
- Layer admission around the generated replay mount. Hyper owns HTTP/1 ordering; a 250 ms refusal write deadline and a two-second connection progress deadline also cover pipelines that cannot advance to the refusal.
- Use a capped enqueue into the existing tick for unpublished job reads, with a one-shot reply. Drop the reply and any active read permit before parking. Use the existing publication keys, replay index, cursor and response producer.

## Rollback

Route replay back to the legacy backend before disabling the private listener. No state migration.
