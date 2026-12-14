## Design

The coordinator passes the repository identity to the base image build, which labels the immutable version. A persistent Docker volume claims one publisher instance per engine. That runner holds a file lock per alias in its own state until inspection and tagging finish; the operating system releases the lock if the publisher exits. Refusal leaves the version usable and records a warning in the build log and job diagnostic.
