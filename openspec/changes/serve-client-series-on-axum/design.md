## Design

Both listeners use the same generated mount and handler. Give private series reads four independent permits and include them in the listener's blocking thread limit. Reuse the buffered read dispatcher so the synchronous tick wait and generated response encoding run off the executor. A disconnect does not release a permit while work is still running. Keep the request-body deadline and give the completed response a fresh write deadline.

Keep the legacy wire behavior, including 400 for an omitted `id`, 404 for an unknown run, and the existing body and response caps. Do not change page history, storage, the contract or deployment routing.
