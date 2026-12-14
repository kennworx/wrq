## Why

The Ended jobs page (#222/#224) shows an ended job's outcome and a one-line explanation, but the API sent no exit code for a failed job and no text for the result a check was expected to find, and `GET /api/history` sent every ended job on every read (#240).

## What Changes

- Job records (`/api/jobs`, `/api/jobs/:id`, `/api/history`) gain `exit_code` (the code of a `failed` job, else null) and `expected` (the text of the violation a TLA or Quint check that passed was expected to find, else null).
- `GET /api/history` answers `{total, jobs}`, newest first, and takes `limit` and `offset`. **BREAKING** for a client of `/api/history`: the body was an array. The web page is the only client in this repository.
- The Ended jobs page reads one page at a time and its explanation uses `expected`.

## Impact

`wrq-coordinator` (`http_views.rs`, `http.rs`), `ui` (`api.ts`, `Ended.tsx`, `History.tsx`), `just/lib/shots.js`.
