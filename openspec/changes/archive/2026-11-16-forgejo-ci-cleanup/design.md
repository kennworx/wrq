## Design

The generated runner config names the wrq job's labelled network. Task containers on that
network identify the resources to clean. Persist cleanup candidates before removing containers
so a restart can finish the cleanup. Leave mounted volumes and report their name, creation time and mounting container. Never remove
volumes through task cleanup.
