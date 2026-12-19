FROM mirror.gcr.io/library/alpine:3.20
CMD test "$PROBE_VALUE" = yes && touch /probe/service-ok && exec tail -f /dev/null
