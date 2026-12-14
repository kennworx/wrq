## Decisions

The existing generated mounts choose the paths, methods and codecs. Both listeners call the same version readers. On the private listener, first drain the request up to the legacy body limit, even for an unsupported method. Then acquire one of four permits without waiting and run the generated service on a blocking thread, including its JSON encoding. The permit follows the work if the caller disconnects. This does not use replay admission.

The private reads keep the connection deadline, legacy response limit and timing header. For HEAD, preserve the legacy length of the empty-error diagnostic on server errors without sending the body. A pre-dispatch body refusal does not inherit the generated method fallback's `Allow` header. The legacy listener remains available as before; proxy routing, listener defaults and replay policy are unchanged.
