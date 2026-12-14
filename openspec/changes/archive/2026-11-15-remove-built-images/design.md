Compose build labels identify candidates but can be inherited by other images. After Compose
creates the project, the runner records image IDs from containers of services declaring a build,
before starting them. Cleanup removes only recorded IDs and the runtime protects dependent images
and containers. The sweep reports unrecorded labelled images as ambiguous. If a build is interrupted
before recording, safety takes precedence over automatic removal. Deferred recorded images retain
their attempt record until the sweep can remove them.
