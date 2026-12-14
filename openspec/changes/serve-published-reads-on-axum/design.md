The private listener mounts the two TypeSpec-generated operations alongside the existing version reads. Both listeners use the same published snapshot readers and generated codecs. The private listener reuses its request cap, timing and reply boundary, and runs each read and its JSON encoding off the executor under the existing four-permit bound, independently of replay admission.

Global preflight remains on the legacy listener. The later global OPTIONS and fallback cut in #1743 owns that migration; this change adds no handwritten route or method.
