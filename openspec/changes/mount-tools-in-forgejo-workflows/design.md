## Decisions

- A create that already mounts the shared tools volume gets the scripts bind. Use the existing script bytes and permissions from the declared-image route, without probing the image or changing the entrypoint.
- The source lives beside the filtering socket directory, outside the one-job's own socket mount. A recovered socket prepares a fresh copy without rewriting scripts that surviving containers can see.
- Refuse the create if the source cannot be prepared and preserve the engine's mount errors. The workflow, not the socket, wraps each independent tool-using step.
