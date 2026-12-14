## Decisions

Submit and wait for one configuration at a time. Read the ended verdict and
running time and the checker summary or witness trace. Keep the table on failure.

Verify the returned package hashes against the local submission inputs. Seal the
inputs, rows and full job ids so the offline gate detects staleness and a verified
witness row is reusable for the same content id after its log expires.

For Quint, use the model directory's Git-visible `.qnt` files and resolve
transitive `from` paths relative to the importing file. The client and the
freshness check select the same inputs. Do not change TLA+ module collection.
