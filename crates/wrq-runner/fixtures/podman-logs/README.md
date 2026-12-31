# Podman log responses

Raw, unmodified HTTP/1.0 responses captured on 2026-11-15 from rootless Podman 5.4.2
through its Docker-compatible API 1.41. Each file contains the HTTP headers and
binary multiplexed body, including the original timestamps. These are test data, not text
files to normalize. No credentials are present.

Three short containers used the existing `mirror.gcr.io/library/alpine:3.20` image with
`--pull=never --label wrq.log-probe=w756-51 --cpus 4 --memory 8g`. Their `sh -c` commands were:

- plain: `echo ok; sleep 6`
- mixed: `echo out-1; echo err-1 >&2; echo out-2; echo err-2 >&2; sleep 6`
- empty: `:; sleep 6`

The runner forces `tty: false` and `stdin_open: false` in its compose override; inspect
confirmed `Config.Tty=false` for each probe. There is no TTY fixture because the runner
does not request a TTY. `live` responses were read while the container was running (inspect
confirmed it after each response); `exited` responses were read after `docker wait` returned.
Stdout and stderr were requested separately, exactly as the runner does.

With `$context` pointing to the Podman Docker context, capture used
`docker --context "$context" system dial-stdio`, writing and flushing this request to
its stdin, then reading stdout to EOF while leaving stdin open:

```http
GET /containers/<id>/logs?stdout=1&timestamps=1 HTTP/1.0
Host: docker

```

For stderr the query used `stderr=1`. The `.http` file is stdout verbatim. All containers
were removed with `docker --context "$context" rm -f` on the IDs returned by
`docker --context "$context" ps -aq --filter label=wrq.log-probe=w756-51`; the same filter then
returned zero containers. No networks, volumes or images were created.

The plain stdout frame starts `01 00 00 00 00 00 00 1d` (29 payload bytes), followed by
`2026-11-15T14:16:44+03:00 ok\n`. Its timestamp prefix occupies 26 bytes, rather than
Docker's fixed 31-byte nanosecond UTC prefix. The old minimum frame length rejected it;
the mixed frames were long enough but the old fixed prefix consumed job text.
