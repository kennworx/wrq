## Design

Keep this journal separate from advisory `image_uses` rows. At combined startup, advance the inclusive unknown cutoff to at least startup time. The new process cannot establish coverage for its predecessor, downtime or a fallback release. Lack of an available journal is not proof of no gaps.

An operation can reserve a durable unresolved scope. Restart is not evidence that the engine has stopped, so it leaves pending scopes untouched. The store refuses new scopes at its capacity instead of evicting a pending scope. An eventual caller must handle refusal as unknown coverage, not as a successful record.

For a consumer known to have stopped with no receipt, atomically remove the pending scope and advance the cutoff through its settlement. A future trailing-window proof needs to start strictly after the most recent gap, so no list of older settled gaps is needed. This slice gives no positive coverage and has no execution or deletion caller.
