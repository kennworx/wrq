## Decisions

Keep the mount and host cap unchanged. A shared image script resolves the selector identically for the command entry and installer. The wrapper checks mise's resolved environment before replacing itself with the requested command. Compose supplies only shared settings; it does not select a project.

Keep the existing lock inode so old and new images still serialize installs. Never migrate legacy files or repoint their absolute symlinks. New namespaces use new paths; the cap includes both layouts. Same-project jobs still rely on the existing Rust verification and stage protection. This is cooperative isolation, not a security boundary.
