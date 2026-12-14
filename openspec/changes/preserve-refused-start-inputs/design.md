## Decision

Under the archive lock, check the durable accepted set when a claimed start has neither live nor expired attempt facts. If the set contains the attempt or cannot be read reliably, return uncertainty rather than permission to requeue.

The pool retains the original `PoolJob`, stable FIFO key and first marker in the same ledger value as its selected admission. A proven refusal can restore that entry and release the reservation in one state transition. Normal settlement drops the saved placement inputs. No coordinator path invokes the requeue transition in this slice.
