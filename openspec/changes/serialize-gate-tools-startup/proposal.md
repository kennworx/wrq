## Why

A wrq gate's mise activation can rewrite a public Rust entry while another installer is verifying it, causing a false exit 70 (#1387).

## What Changes

Serialize gate and runner-version mise activation and restoration with installer verification using the existing tools volume install lock. Use the activated PATH for TypeSpec. Log the entry checked under the lock; keep the existing refusal to repair an installed tool that fails verification.

## Capabilities

### Modified Capabilities

- `tools-volume`: Serialize gate activation and Rust verification.
