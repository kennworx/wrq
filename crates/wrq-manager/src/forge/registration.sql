CREATE TABLE registration (
    id INTEGER PRIMARY KEY,
    pool_key TEXT NOT NULL,
    runner_id INTEGER NOT NULL CHECK (runner_id <> 0),
    name TEXT NOT NULL CHECK (length(name) > 0),
    state TEXT NOT NULL,
    attempt TEXT,
    nonce TEXT,
    UNIQUE (pool_key, runner_id),
    CHECK ((state = 'idle' AND attempt IS NULL AND nonce IS NULL)
        OR (state = 'leased' AND attempt IS NOT NULL AND length(attempt) > 0
            AND nonce IS NOT NULL AND length(nonce) = 36))
) STRICT;

CREATE TABLE gitea_runner (
    registration INTEGER PRIMARY KEY REFERENCES registration ON DELETE CASCADE,
    address TEXT NOT NULL CHECK (length(address) > 0),
    uuid TEXT NOT NULL CHECK (length(trim(uuid)) > 0),
    token TEXT NOT NULL CHECK (length(trim(token)) > 0),
    label_count INTEGER NOT NULL CHECK (label_count > 0)
) STRICT;

CREATE TABLE gitea_label (
    registration INTEGER NOT NULL REFERENCES gitea_runner ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    label TEXT NOT NULL CHECK (length(label) > 0),
    PRIMARY KEY (registration, position)
) STRICT;

CREATE TABLE github_settings (
    registration INTEGER NOT NULL REFERENCES registration ON DELETE CASCADE,
    migrated INTEGER NOT NULL CHECK (migrated IN (0,1)),
    pool_id INTEGER NOT NULL,
    github_url TEXT NOT NULL,
    is_hosted_server INTEGER CHECK (is_hosted_server IN (0,1)),
    skip_session_recover INTEGER NOT NULL CHECK (skip_session_recover IN (0,1)),
    pool_name TEXT,
    disable_update INTEGER NOT NULL CHECK (disable_update IN (0,1)),
    server_url TEXT,
    work_folder TEXT,
    monitor_socket_address TEXT,
    use_v2_flow INTEGER NOT NULL CHECK (use_v2_flow IN (0,1)),
    use_runner_admin_flow INTEGER NOT NULL CHECK (use_runner_admin_flow IN (0,1)),
    server_url_v2 TEXT,
    PRIMARY KEY (registration, migrated)
) STRICT;

CREATE TABLE github_credentials (
    registration INTEGER NOT NULL REFERENCES registration ON DELETE CASCADE,
    migrated INTEGER NOT NULL CHECK (migrated IN (0,1)),
    scheme TEXT NOT NULL,
    client_id TEXT NOT NULL CHECK (length(client_id) > 0),
    authorization_url TEXT NOT NULL CHECK (length(authorization_url) > 0),
    require_fips_cryptography INTEGER CHECK (require_fips_cryptography IN (0,1)),
    enable_auth_migration_by_default INTEGER CHECK (enable_auth_migration_by_default IN (0,1)),
    authorization_url_v2 TEXT,
    PRIMARY KEY (registration, migrated)
) STRICT;

CREATE TABLE github_key (
    registration INTEGER PRIMARY KEY REFERENCES registration ON DELETE CASCADE,
    d BLOB NOT NULL CHECK (length(d) > 0),
    dp BLOB NOT NULL CHECK (length(dp) > 0),
    dq BLOB NOT NULL CHECK (length(dq) > 0),
    exponent BLOB NOT NULL CHECK (length(exponent) > 0),
    inverse_q BLOB NOT NULL CHECK (length(inverse_q) > 0),
    modulus BLOB NOT NULL CHECK (length(modulus) > 0),
    p BLOB NOT NULL CHECK (length(p) > 0),
    q BLOB NOT NULL CHECK (length(q) > 0),
    migrated_settings INTEGER NOT NULL CHECK (migrated_settings IN (0,1)),
    migrated_credentials INTEGER NOT NULL CHECK (migrated_credentials IN (0,1))
) STRICT;
