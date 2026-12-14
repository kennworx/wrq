## Why

Projects can require different components from the same locked Rust version. Sharing one mise tree and Rust installation lets one project's install interfere with the other project's running jobs (#941, #1313).

## What Changes

- Select a project namespace before executing the job command. Verify the same selection in the installer.
- Cold-install namespaced mise state, Rust homes and completion records alongside the legacy tree. Keep shared downloads, the install lock and the whole-volume cap.
- Remove the old fixed project paths from the image and Compose environment. Project entry and registry mount changes are a separate part of #941.

## Capabilities

- `tools-volume`: project selection and coexistence with legacy images.

## Impact

Generic job image inputs, Compose tools environment and tools installer. No new volume or runner routing. Do not switch the image alias until the project entries are ready.
