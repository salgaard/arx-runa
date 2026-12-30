//! Canonical SQLCipher schema and manifest-meta helpers.

use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::storage::cloud::login::Login;
use crate::storage::error::StorageError;
use crate::storage::validation::parse_chunk_size_bytes;

/// The version that a vault has after all migrations.
const LATEST_SCHEMA_VERSION: u32 = 13;

/// Canonical SQL schema for Phase 3 manifest storage.
pub(crate) const CANONICAL_SCHEMA: &str = r#"
-- Phase 3 core
CREATE TABLE nodes (
    node_id          TEXT PRIMARY KEY,     -- UUID v4
    parent_id        TEXT REFERENCES nodes(node_id) ON DELETE CASCADE,
    node_type        TEXT NOT NULL         -- 'file' or 'directory'
                         CHECK (node_type IN ('file', 'directory')),
    name             TEXT NOT NULL,        -- plaintext (SQLCipher is the encryption layer)
    created_at       INTEGER NOT NULL,     -- Unix timestamp
    modified_at      INTEGER NOT NULL,     -- Unix timestamp
    size_bytes       INTEGER NOT NULL,     -- original file size (0 for directories)
    file_key_wrapped BLOB                  -- file_key encrypted with key_encryption_key
                                           -- NULL for directories, NOT NULL for files
                         CHECK ((node_type = 'file'      AND file_key_wrapped IS NOT NULL)
                             OR (node_type = 'directory' AND file_key_wrapped IS NULL))
);

CREATE TABLE chunks (
    chunk_id         TEXT PRIMARY KEY,     -- UUID v4
    node_id          TEXT NOT NULL REFERENCES nodes(node_id) ON DELETE CASCADE,
    chunk_index      INTEGER NOT NULL,     -- 0-based
    blob_name        TEXT NOT NULL,        -- UUID v4, no relation to file identity
    size_padded      INTEGER NOT NULL,     -- always equals configured chunk_size_bytes
                                           -- default chunk_size_bytes is 4 MiB (4194304)
    blake3_checksum  BLOB NOT NULL,        -- 32 bytes, over encrypted blob
    UNIQUE(node_id, chunk_index),
    UNIQUE(blob_name)
);

CREATE TABLE manifest_meta (
    key              TEXT PRIMARY KEY,
    value            TEXT NOT NULL
);
-- Initial rows:
-- ('schema_version', '1')
-- ('vault_id', '<uuid>')
-- ('snapshot_counter', '0')
-- last_synced_at is not seeded; set on first successful push
-- ('chunk_size_bytes', '4194304')   -- immutable; validated on every open
-- ('epoch_buffer_enabled', 'false') -- user opt-in at vault creation

-- Cloud deletion durability queue:
CREATE TABLE pending_deletions (
    blob_name        TEXT PRIMARY KEY,      -- UUID v4 blob name queued for cloud deletion
    queued_at        INTEGER NOT NULL       -- Unix timestamp
);

-- Phase 4 placeholder
-- Destination sessions (Phase 4 multi-destination, included here for schema completeness):
CREATE TABLE destination_sessions (
    destination_id   TEXT PRIMARY KEY,          -- UUID v4
    label            TEXT NOT NULL,             -- human-readable name
    destination_type TEXT NOT NULL              -- 'cloud', 'external_drive', 'local_path'
                         CHECK (destination_type IN ('cloud', 'external_drive', 'local_path')),
    rclone_remote_name TEXT NOT NULL,           -- removed in version 13
    rclone_config_blob TEXT NOT NULL,           -- named `login` since version 13
    bucket           TEXT NOT NULL DEFAULT '',  -- bucket/container; empty for local paths
    path_prefix      TEXT NOT NULL DEFAULT '',  -- path prefix within the destination
    is_primary       INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
    backup_mode      TEXT                       -- removed in version 12
                         CHECK (backup_mode IS NULL OR backup_mode IN ('mirror', 'accumulating')),
    created_at       INTEGER NOT NULL
);
-- Constraint: exactly one primary destination per vault (enforced in application logic).

-- Phase 5 canonical (see docs/architecture/designs/file-sharing/design.md §Database Schema)
-- Sharing tables:
CREATE TABLE contacts (
    contact_id       TEXT PRIMARY KEY,
    display_name     TEXT NOT NULL,
    email            TEXT,
    public_key       BLOB NOT NULL,
    created_at       INTEGER NOT NULL
);

CREATE TABLE shares (
    share_id         TEXT PRIMARY KEY,
    file_id          TEXT NOT NULL REFERENCES nodes(node_id) ON DELETE CASCADE,
    contact_id       TEXT NOT NULL REFERENCES contacts(contact_id),
    file_share_id    TEXT NOT NULL,
    cloud_path       TEXT NOT NULL,
    created_at       INTEGER NOT NULL,
    expires_at       INTEGER,             -- NULL = no expiration (Unix timestamp)
    revoked_at       INTEGER
);

CREATE TABLE received_shares (
    share_id             TEXT PRIMARY KEY,
    sender_contact_id    TEXT REFERENCES contacts(contact_id),
    sender_public_key    BLOB NOT NULL,       -- X25519 public key, 32 bytes
    file_id              TEXT NOT NULL,       -- file node identifier (UUID v4)
    file_name            TEXT NOT NULL,
    file_key_wrapped     BLOB NOT NULL,
    chunk_count          INTEGER NOT NULL,
    chunk_size           INTEGER NOT NULL,
    chunk_uuids          TEXT NOT NULL
                             CHECK (json_valid(chunk_uuids)),
    cloud_endpoint       TEXT NOT NULL
                             CHECK (json_valid(cloud_endpoint)),
    expires_at           INTEGER,
    imported_at          INTEGER NOT NULL
);

-- Phase 2.4 / 5 identity table
CREATE TABLE vault_identity (
    id                   INTEGER PRIMARY KEY CHECK (id = 1),
    public_key           BLOB NOT NULL UNIQUE,
    wrapped_private_key  BLOB NOT NULL
);
"#;

/// Applies the canonical manifest schema to a SQLCipher connection.
pub(crate) fn apply_canonical_schema(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(CANONICAL_SCHEMA)
        .map_err(StorageError::from_rusqlite)
}

/// Migrates a schema-version-1 manifest to schema-version-2.
///
/// Idempotent: if `schema_version` is already `'2'`, commits immediately and returns `Ok`.
/// Must be called before `validate_manifest_meta` on any vault opened from disk.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Create `epoch_blobs` table.
/// 2. Recreate `chunks` with nullable epoch-blob foreign-key columns and a CHECK constraint
///    ensuring that a chunk belongs to exactly one of: a standalone blob or an epoch blob.
/// 3. Create `epoch_buffer` table.
/// 4. Bump `schema_version` to `'2'`.
pub(crate) fn apply_epoch_v2_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 2) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        CREATE TABLE epoch_blobs (
            epoch_blob_id    TEXT PRIMARY KEY,
            blob_name        TEXT NOT NULL UNIQUE,
            file_key_wrapped BLOB NOT NULL,
            size_padded      INTEGER NOT NULL,
            blake3_checksum  BLOB NOT NULL
        );

        CREATE TABLE chunks_new (
            chunk_id         TEXT PRIMARY KEY,
            node_id          TEXT NOT NULL REFERENCES nodes(node_id) ON DELETE CASCADE,
            chunk_index      INTEGER NOT NULL,
            blob_name        TEXT,
            size_padded      INTEGER NOT NULL,
            blake3_checksum  BLOB NOT NULL,
            epoch_blob_id    TEXT REFERENCES epoch_blobs(epoch_blob_id),
            byte_offset      INTEGER,
            byte_length      INTEGER,
            UNIQUE(node_id, chunk_index),
            CHECK (
                (blob_name IS NOT NULL AND epoch_blob_id IS NULL
                     AND byte_offset IS NULL AND byte_length IS NULL) OR
                (blob_name IS NULL AND epoch_blob_id IS NOT NULL
                     AND byte_offset IS NOT NULL AND byte_length IS NOT NULL)
            )
        );
        CREATE UNIQUE INDEX idx_chunks_blob_name ON chunks_new(blob_name) WHERE blob_name IS NOT NULL;
        INSERT INTO chunks_new (chunk_id, node_id, chunk_index, blob_name, size_padded, blake3_checksum)
            SELECT chunk_id, node_id, chunk_index, blob_name, size_padded, blake3_checksum FROM chunks;
        DROP TABLE chunks;
        ALTER TABLE chunks_new RENAME TO chunks;

        CREATE TABLE IF NOT EXISTS epoch_buffer (
            entry_id    TEXT PRIMARY KEY,
            node_id     TEXT NOT NULL REFERENCES nodes(node_id) ON DELETE CASCADE,
            plaintext   BLOB NOT NULL,
            size_bytes  INTEGER NOT NULL,
            queued_at   INTEGER NOT NULL
        );

        UPDATE manifest_meta SET value = '2' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Migrates a schema-version-2 manifest to schema-version-3.
///
/// Idempotent: if `schema_version` is already `'3'`, commits immediately and returns `Ok`.
/// Must be called after `apply_epoch_v2_migration` on any vault opened from disk.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Add `download_key_id` column to `shares` (nullable TEXT).
/// 2. Add `receipt_requested` column to `shares` (INTEGER NOT NULL DEFAULT 0).
/// 3. Add `receipt_received_at` column to `shares` (nullable INTEGER).
/// 4. Bump `schema_version` to `'3'`.
pub(crate) fn apply_sharing_v3_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 3) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        ALTER TABLE shares ADD COLUMN download_key_id TEXT;
        ALTER TABLE shares ADD COLUMN receipt_requested INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE shares ADD COLUMN receipt_received_at INTEGER;
        UPDATE manifest_meta SET value = '3' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Adds the `import_receipt_received_at` column introduced in sharing v4.
///
/// Idempotent: if `schema_version` is already `'4'`, commits immediately and returns.
pub(crate) fn apply_sharing_v4_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 4) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        ALTER TABLE shares ADD COLUMN import_receipt_received_at INTEGER;
        UPDATE manifest_meta SET value = '4' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Adds the `backup_upload_failures` tracking table introduced in Phase 7.
///
/// Idempotent: if `schema_version` is already `'5'`, commits immediately and returns.
/// Must be called after `apply_sharing_v4_migration` on any vault opened from disk.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Create `backup_upload_failures` table.
/// 2. Bump `schema_version` to `'5'`.
pub(crate) fn apply_backup_v5_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 5) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS backup_upload_failures (
            blob_name       TEXT NOT NULL,
            destination_id  TEXT NOT NULL,
            failed_at       INTEGER NOT NULL,
            retry_count     INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (blob_name, destination_id)
        );
        UPDATE manifest_meta SET value = '5' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Adds the `pending_backup` queue table introduced in Phase 7 (event-driven mirror sync).
///
/// Idempotent: if `schema_version` is already `'6'`, commits immediately and returns.
/// Must be called after `apply_backup_v5_migration` on any vault opened from disk.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Create `pending_backup` table.
/// 2. Bump `schema_version` to `'6'`.
pub(crate) fn apply_pending_backup_v6_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 6) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS pending_backup (
            blob_name      TEXT NOT NULL,
            destination_id TEXT NOT NULL,
            PRIMARY KEY (blob_name, destination_id)
        );
        UPDATE manifest_meta SET value = '6' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Adds the `device_id` column to `destination_sessions` (schema v7).
///
/// Idempotent: if `schema_version` is already `'7'`, commits immediately and returns.
/// Must be called after `apply_pending_backup_v6_migration` on any vault opened from disk.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Add nullable `device_id TEXT` column to `destination_sessions`.
/// 2. Bump `schema_version` to `'7'`.
pub(crate) fn apply_device_id_v7_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 7) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "ALTER TABLE destination_sessions ADD COLUMN device_id TEXT;
         UPDATE manifest_meta SET value = '7' WHERE key = 'schema_version';",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Adds the `sharing_config` table and `download_folder_id` column (schema v8).
///
/// Idempotent: if `schema_version` is already `'8'`, commits immediately and returns.
/// Must be called after `apply_device_id_v7_migration` on any vault opened from disk.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Create `sharing_config` table for provider-specific sharing setup (e.g. GDrive SA JSON).
/// 2. Add nullable `download_folder_id TEXT` column to `shares` (Drive folder ID for revocation).
/// 3. Bump `schema_version` to `'8'`.
pub(crate) fn apply_gdrive_sharing_v8_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 8) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS sharing_config (
            config_id      TEXT PRIMARY KEY,
            destination_id TEXT,
            provider       TEXT NOT NULL CHECK (provider IN ('gdrive')),
            config_json    TEXT NOT NULL CHECK (json_valid(config_json)),
            created_at     INTEGER NOT NULL,
            updated_at     INTEGER NOT NULL
        );
        ALTER TABLE shares ADD COLUMN download_folder_id TEXT;
        UPDATE manifest_meta SET value = '8' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Fixes two data-integrity issues introduced before schema v9 (schema v9).
///
/// Idempotent: if `schema_version` is already `'9'`, commits immediately and returns.
/// Must be called after `apply_gdrive_sharing_v8_migration` on any vault opened from disk.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Delete any NULL `blob_name` rows from `pending_deletions` (orphaned by a prior bug where
///    epoch-buffered chunk deletes inserted NULL instead of the epoch blob's name).
/// 2. Recreate `shares` with `ON DELETE CASCADE` on `file_id` so deleting a vault node
///    automatically removes its share rows, preventing "FOREIGN KEY constraint failed" errors.
/// 3. Bump `schema_version` to `'9'`.
pub(crate) fn apply_shares_cascade_v9_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 9) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        DELETE FROM pending_deletions WHERE blob_name IS NULL;

        CREATE TABLE shares_new (
            share_id                  TEXT PRIMARY KEY,
            file_id                   TEXT NOT NULL REFERENCES nodes(node_id) ON DELETE CASCADE,
            contact_id                TEXT NOT NULL REFERENCES contacts(contact_id),
            file_share_id             TEXT NOT NULL,
            cloud_path                TEXT NOT NULL,
            created_at                INTEGER NOT NULL,
            expires_at                INTEGER,
            revoked_at                INTEGER,
            download_key_id           TEXT,
            receipt_requested         INTEGER NOT NULL DEFAULT 0,
            receipt_received_at       INTEGER,
            import_receipt_received_at INTEGER,
            download_folder_id        TEXT
        );
        INSERT INTO shares_new SELECT
            share_id, file_id, contact_id, file_share_id, cloud_path,
            created_at, expires_at, revoked_at,
            download_key_id, receipt_requested, receipt_received_at,
            import_receipt_received_at, download_folder_id
        FROM shares;
        DROP TABLE shares;
        ALTER TABLE shares_new RENAME TO shares;

        UPDATE manifest_meta SET value = '9' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Adds the `file_shares` table holding the per-file-share re-encryption snapshot (schema v10).
///
/// Idempotent: if `schema_version` is already `'10'`, commits immediately and returns.
/// Must be called after `apply_shares_cascade_v9_migration` on any vault opened from disk.
///
/// Each shared file is re-encrypted under a fresh share file key and a fresh share `file_id`
/// before upload, so the recipient never receives a vault-internal (possibly cross-file
/// epoch-blob) key. This table persists that snapshot so additional recipients of the same
/// `file_share_id` reuse the identical key, blob names, and chunk layout.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Create `file_shares` keyed by `file_share_id`.
/// 2. Bump `schema_version` to `'10'`.
pub(crate) fn apply_file_shares_v10_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 10) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        CREATE TABLE file_shares (
            file_share_id          TEXT PRIMARY KEY,
            share_file_id          TEXT NOT NULL,
            share_file_key_wrapped BLOB NOT NULL,
            chunk_uuids            TEXT NOT NULL CHECK (json_valid(chunk_uuids)),
            chunk_size             INTEGER NOT NULL,
            file_size              INTEGER NOT NULL,
            file_name              TEXT NOT NULL,
            created_at             INTEGER NOT NULL
        );

        UPDATE manifest_meta SET value = '10' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Adds the history of the list of files (schema v11), see [`crate::storage::list_history`].
///
/// Idempotent: if `schema_version` is already `'11'`, commits immediately and returns.
/// Must be called after `apply_file_shares_v10_migration` on any vault opened from disk.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Create `syncs` and `deleted_nodes`.
/// 2. Create the trigger that records deletions. It also runs for everything in a deleted folder.
/// 3. Bump `schema_version` to `'11'`.
pub(crate) fn apply_list_history_v11_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 11) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        CREATE TABLE syncs (sync_id TEXT PRIMARY KEY) WITHOUT ROWID;
        CREATE TABLE deleted_nodes (node_id TEXT PRIMARY KEY) WITHOUT ROWID;

        CREATE TRIGGER record_deletion AFTER DELETE ON nodes BEGIN
            INSERT OR IGNORE INTO deleted_nodes (node_id) VALUES (OLD.node_id);
        END;

        UPDATE manifest_meta SET value = '11' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Removes the mode of a backup (schema v12), because all backups work the same way now.
///
/// Idempotent: if `schema_version` is already `'12'`, commits immediately and returns.
/// Must be called after `apply_list_history_v11_migration` on any vault opened from disk.
///
/// Migration steps (single `BEGIN IMMEDIATE` transaction):
/// 1. Remove the column `backup_mode` from `destination_sessions`.
/// 2. Bump `schema_version` to `'12'`.
pub(crate) fn apply_backup_mode_v12_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 12) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    conn.execute_batch(
        "
        ALTER TABLE destination_sessions DROP COLUMN backup_mode;
        UPDATE manifest_meta SET value = '12' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// Gives the login of a storage its own form (schema v13): JSON instead of a section of an rclone config, and
/// without a name for it.
///
/// Idempotent: if `schema_version` is already `'13'`, commits immediately and returns.
/// Must be called after `apply_backup_mode_v12_migration` on any vault opened from disk.
///
/// A cloud whose login can't be read is removed from the list, and the user adds it again. A folder has no login.
pub(crate) fn apply_login_v13_migration(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from_rusqlite)?;

    let version = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?
        .ok_or_else(|| {
            StorageError::Database("missing manifest_meta key: schema_version".to_owned())
        })?;

    if is_at_least(&version, 13) {
        conn.execute_batch("COMMIT")
            .map_err(StorageError::from_rusqlite)?;
        return Ok(());
    }

    let clouds = {
        let mut statement = conn
            .prepare(
                "SELECT destination_id, rclone_config_blob FROM destination_sessions
                 WHERE destination_type = 'cloud'",
            )
            .map_err(StorageError::from_rusqlite)?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                Zeroizing::new(row.get::<_, String>(1)?),
            ))
        });
        rows.and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(StorageError::from_rusqlite)?
    };
    for (destination_id, section) in clouds {
        let login = Login::from_section(&section).ok();
        let login = login.and_then(|login| serde_json::to_string(&login).ok());
        let changed = match login.map(Zeroizing::new) {
            Some(login) => conn.execute(
                "UPDATE destination_sessions SET rclone_config_blob = ?2 WHERE destination_id = ?1",
                (&destination_id, &*login),
            ),
            None => {
                tracing::warn!(
                    destination_id,
                    "the login of a storage can't be read any more"
                );
                conn.execute(
                    "DELETE FROM destination_sessions WHERE destination_id = ?1",
                    [&destination_id],
                )
            }
        };
        changed.map_err(StorageError::from_rusqlite)?;
    }

    conn.execute_batch(
        "
        ALTER TABLE destination_sessions RENAME COLUMN rclone_config_blob TO login;
        ALTER TABLE destination_sessions DROP COLUMN rclone_remote_name;
        UPDATE manifest_meta SET value = '13' WHERE key = 'schema_version';
        ",
    )
    .map_err(StorageError::from_rusqlite)?;

    conn.execute_batch("COMMIT")
        .map_err(StorageError::from_rusqlite)?;

    Ok(())
}

/// SQL that turns the database of a new vault into one from version 0.1.10, which had schema v10.
#[cfg(test)]
pub(crate) const BACK_TO_SCHEMA_V10: &str = "
    ALTER TABLE destination_sessions RENAME COLUMN login TO rclone_config_blob;
    ALTER TABLE destination_sessions ADD COLUMN rclone_remote_name TEXT NOT NULL DEFAULT '';
    ALTER TABLE destination_sessions ADD COLUMN backup_mode TEXT
        CHECK (backup_mode IS NULL OR backup_mode IN ('mirror', 'accumulating'));
    DROP TRIGGER record_deletion;
    DROP TABLE deleted_nodes;
    DROP TABLE syncs;
    UPDATE manifest_meta SET value = '10' WHERE key = 'schema_version';";

/// Returns whether the vault already has this version of the schema, or a later one.
fn is_at_least(schema_version: &str, minimum: u32) -> bool {
    schema_version
        .parse::<u32>()
        .is_ok_and(|version| version >= minimum)
}

/// Verifies the active SQLCipher key by reading `sqlite_master`.
pub(crate) fn verify_sqlcipher_key(conn: &Connection) -> Result<(), StorageError> {
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_row| Ok(()))
        .map_err(StorageError::from_rusqlite)
}

/// Runs low-level SQLite integrity checks for schema and foreign keys.
pub(crate) fn validate_schema_integrity(conn: &Connection) -> Result<(), StorageError> {
    let integrity_result = conn
        .query_row("PRAGMA integrity_check(1)", [], |row| {
            row.get::<_, String>(0)
        })
        .map_err(StorageError::from_rusqlite)?;
    if integrity_result != "ok" {
        return Err(StorageError::Database(format!(
            "schema integrity check failed: {integrity_result}"
        )));
    }

    let foreign_key_violation = conn
        .query_row("PRAGMA foreign_key_check", [], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .optional()
        .map_err(StorageError::from_rusqlite)?;
    if let Some((table, rowid, parent, fkid)) = foreign_key_violation {
        return Err(StorageError::Database(format!(
            "schema foreign key check failed: table={table}, rowid={rowid}, parent={}, fkid={fkid}",
            parent.unwrap_or_else(|| "unknown".to_owned())
        )));
    }

    Ok(())
}

/// Seeds required `manifest_meta` rows for first-open vault initialization.
pub(crate) fn seed_manifest_meta(
    conn: &Connection,
    vault_id: Uuid,
    chunk_size_bytes: u64,
    epoch_buffer_enabled: bool,
) -> Result<(), StorageError> {
    let epoch_buffer_enabled = if epoch_buffer_enabled {
        "true"
    } else {
        "false"
    };
    let chunk_size_bytes = chunk_size_bytes.to_string();
    let vault_id = vault_id.hyphenated().to_string();
    conn.execute(
        "INSERT OR IGNORE INTO manifest_meta (key, value) VALUES ('schema_version', '1')",
        [],
    )
    .map_err(StorageError::from_rusqlite)?;
    conn.execute(
        "INSERT OR IGNORE INTO manifest_meta (key, value) VALUES ('snapshot_counter', '0')",
        [],
    )
    .map_err(StorageError::from_rusqlite)?;
    conn.execute(
        "INSERT OR IGNORE INTO manifest_meta (key, value) VALUES ('vault_id', ?1)",
        params![vault_id],
    )
    .map_err(StorageError::from_rusqlite)?;
    conn.execute(
        "INSERT OR IGNORE INTO manifest_meta (key, value) VALUES ('chunk_size_bytes', ?1)",
        params![chunk_size_bytes],
    )
    .map_err(StorageError::from_rusqlite)?;
    conn.execute(
        "INSERT OR IGNORE INTO manifest_meta (key, value) VALUES ('epoch_buffer_enabled', ?1)",
        params![epoch_buffer_enabled],
    )
    .map_err(StorageError::from_rusqlite)?;
    Ok(())
}

/// Validates immutable `manifest_meta` constraints required by design invariants.
pub(crate) fn validate_manifest_meta(conn: &Connection) -> Result<(), StorageError> {
    let schema_version = manifest_meta_value(conn, "schema_version")?;
    if !schema_version
        .parse::<u32>()
        .is_ok_and(|version| (1..=LATEST_SCHEMA_VERSION).contains(&version))
    {
        return Err(StorageError::Database(format!(
            "invalid schema_version: expected 1 to {LATEST_SCHEMA_VERSION}"
        )));
    }

    let vault_id = manifest_meta_value(conn, "vault_id")?;
    Uuid::parse_str(&vault_id)
        .map_err(|_| StorageError::Database("invalid vault_id: not a UUID".to_owned()))?;

    let snapshot_counter = manifest_meta_value(conn, "snapshot_counter")?;
    snapshot_counter.parse::<u64>().map_err(|_| {
        StorageError::Database("invalid snapshot_counter: not an unsigned integer".to_owned())
    })?;

    let chunk_size_value = manifest_meta_value(conn, "chunk_size_bytes")?;
    parse_chunk_size_bytes(&chunk_size_value)?;

    let epoch_value = manifest_meta_value(conn, "epoch_buffer_enabled")?;
    if epoch_value != "true" && epoch_value != "false" {
        return Err(StorageError::Database(
            "invalid epoch_buffer_enabled: expected true|false".to_owned(),
        ));
    }

    Ok(())
}

fn manifest_meta_value(conn: &Connection, key: &str) -> Result<String, StorageError> {
    let value = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?;
    value.ok_or_else(|| StorageError::Database(format!("missing manifest_meta key: {key}")))
}

#[cfg(test)]
mod tests {
    use rusqlite::{Connection, OptionalExtension, params};
    use uuid::Uuid;

    use super::{
        apply_backup_v5_migration, apply_canonical_schema, apply_device_id_v7_migration,
        apply_epoch_v2_migration, apply_file_shares_v10_migration,
        apply_gdrive_sharing_v8_migration, apply_pending_backup_v6_migration,
        apply_shares_cascade_v9_migration, apply_sharing_v3_migration, apply_sharing_v4_migration,
        seed_manifest_meta, validate_manifest_meta, validate_schema_integrity,
    };
    use crate::storage::error::StorageError;

    /// Verifies valid seeded manifest metadata passes validation.
    #[test]
    fn test_validate_manifest_meta_accepts_valid_seed() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");

        let result = validate_manifest_meta(&conn);

        assert!(result.is_ok());
    }

    /// Verifies the database itself refuses a second identity key.
    #[test]
    fn test_vault_identity_second_row_is_rejected() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        let insert = "INSERT INTO vault_identity (id, public_key, wrapped_private_key) \
                      VALUES (?1, ?2, ?3)";
        conn.execute(insert, params![1, vec![1u8; 32], vec![2u8; 72]])
            .expect("first identity should be accepted");

        let result = conn.execute(insert, params![2, vec![3u8; 32], vec![4u8; 72]]);

        assert!(result.is_err());
    }

    /// Verifies low-level schema checks pass for a valid schema.
    #[test]
    fn test_validate_schema_integrity_accepts_valid_schema() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");

        let result = validate_schema_integrity(&conn);

        assert!(result.is_ok());
    }

    /// Verifies low-level schema checks reject foreign-key violations.
    #[test]
    fn test_validate_schema_integrity_rejects_foreign_key_violations() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        conn.execute_batch("PRAGMA foreign_keys = OFF;")
            .expect("foreign key enforcement should be disabled for setup");
        conn.execute(
            "INSERT INTO chunks (chunk_id, node_id, chunk_index, blob_name, size_padded, blake3_checksum)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                Uuid::new_v4().hyphenated().to_string(),
                Uuid::new_v4().hyphenated().to_string(),
                0i64,
                Uuid::new_v4().hyphenated().to_string(),
                4_194_304i64,
                vec![7u8; 32]
            ],
        )
        .expect("invalid chunk row should insert when foreign keys are disabled");

        let result = validate_schema_integrity(&conn);

        assert!(
            matches!(result, Err(StorageError::Database(message)) if message.contains("foreign key"))
        );
    }

    /// Verifies out-of-range chunk sizes are rejected.
    #[test]
    fn test_validate_manifest_meta_rejects_out_of_range_chunk_size() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 131_071, false).expect("seed should succeed");

        let result = validate_manifest_meta(&conn);

        assert!(
            matches!(result, Err(StorageError::Database(message)) if message.contains("chunk_size_bytes"))
        );
    }

    /// Verifies non-boolean epoch flag values are rejected.
    #[test]
    fn test_validate_manifest_meta_rejects_invalid_epoch_flag() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        conn.execute(
            "UPDATE manifest_meta SET value = 'invalid' WHERE key = 'epoch_buffer_enabled'",
            [],
        )
        .expect("test setup should update epoch flag");

        let result = validate_manifest_meta(&conn);

        assert!(
            matches!(result, Err(StorageError::Database(message)) if message.contains("epoch_buffer_enabled"))
        );
    }

    /// Verifies unsupported schema versions are rejected.
    #[test]
    fn test_validate_manifest_meta_rejects_invalid_schema_version() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        conn.execute(
            "UPDATE manifest_meta SET value = '99' WHERE key = 'schema_version'",
            [],
        )
        .expect("test setup should update schema_version");

        let result = validate_manifest_meta(&conn);

        assert!(
            matches!(result, Err(StorageError::Database(message)) if message.contains("schema_version"))
        );
    }

    /// Verifies non-UUID vault identifiers are rejected.
    #[test]
    fn test_validate_manifest_meta_rejects_invalid_vault_id() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        conn.execute(
            "UPDATE manifest_meta SET value = 'not-a-uuid' WHERE key = 'vault_id'",
            [],
        )
        .expect("test setup should update vault_id");

        let result = validate_manifest_meta(&conn);

        assert!(
            matches!(result, Err(StorageError::Database(message)) if message.contains("vault_id"))
        );
    }

    /// Verifies non-integer snapshot counters are rejected.
    #[test]
    fn test_validate_manifest_meta_rejects_invalid_snapshot_counter() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        conn.execute(
            "UPDATE manifest_meta SET value = 'invalid' WHERE key = 'snapshot_counter'",
            [],
        )
        .expect("test setup should update snapshot_counter");

        let result = validate_manifest_meta(&conn);

        assert!(
            matches!(result, Err(StorageError::Database(message)) if message.contains("snapshot_counter"))
        );
    }

    /// Verifies missing required manifest-meta keys are rejected.
    #[test]
    fn test_validate_manifest_meta_rejects_missing_required_key() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        conn.execute("DELETE FROM manifest_meta WHERE key = 'vault_id'", [])
            .expect("test setup should remove vault_id");

        let result = validate_manifest_meta(&conn);

        assert!(
            matches!(result, Err(StorageError::Database(message)) if message.contains("missing manifest_meta key: vault_id"))
        );
    }

    /// Verifies that `apply_epoch_v2_migration` migrates a version-1 schema to version 2.
    #[test]
    fn test_apply_epoch_v2_migration_upgrades_version_1_to_2() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");

        apply_epoch_v2_migration(&conn).expect("migration should succeed");

        let version: String = conn
            .query_row(
                "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .expect("schema_version should be readable");
        assert_eq!(version, "2");

        let result = validate_manifest_meta(&conn);
        assert!(result.is_ok());
    }

    /// Verifies that `apply_epoch_v2_migration` is idempotent when already at version 2.
    #[test]
    fn test_apply_epoch_v2_migration_is_idempotent_when_already_at_version_2() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        apply_epoch_v2_migration(&conn).expect("first migration should succeed");

        let result = apply_epoch_v2_migration(&conn);

        assert!(result.is_ok());
    }

    /// Verifies that existing chunk rows survive the version-2 migration.
    #[test]
    fn test_apply_epoch_v2_migration_preserves_existing_chunk_rows() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");

        let node_id = Uuid::new_v4().hyphenated().to_string();
        conn.execute(
            "INSERT INTO nodes (node_id, parent_id, node_type, name, created_at, modified_at, size_bytes, file_key_wrapped)
             VALUES (?1, NULL, 'file', 'test.txt', 1, 1, 42, ?2)",
            params![node_id, vec![0u8; 72]],
        )
        .expect("node should insert");

        let chunk_id = Uuid::new_v4().hyphenated().to_string();
        let blob_name = Uuid::new_v4().hyphenated().to_string();
        conn.execute(
            "INSERT INTO chunks (chunk_id, node_id, chunk_index, blob_name, size_padded, blake3_checksum)
             VALUES (?1, ?2, 0, ?3, 4194304, ?4)",
            params![chunk_id, node_id, blob_name, vec![1u8; 32]],
        )
        .expect("chunk should insert");

        apply_epoch_v2_migration(&conn).expect("migration should succeed");

        let count: i64 = conn
            .query_row("SELECT count(*) FROM chunks", [], |row| row.get(0))
            .expect("chunk count should be readable");
        assert_eq!(count, 1);
    }

    /// Verifies that `apply_sharing_v3_migration` migrates a version-2 schema to version 3.
    #[test]
    fn test_apply_sharing_v3_migration_upgrades_version_2_to_3() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        apply_epoch_v2_migration(&conn).expect("v2 migration should succeed");

        apply_sharing_v3_migration(&conn).expect("v3 migration should succeed");

        let version: String = conn
            .query_row(
                "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .expect("schema_version should be readable");
        assert_eq!(version, "3");

        let result = validate_manifest_meta(&conn);
        assert!(result.is_ok());
    }

    /// Verifies that `apply_sharing_v3_migration` is idempotent when already at version 3.
    #[test]
    fn test_apply_sharing_v3_migration_is_idempotent_when_already_at_version_3() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        apply_epoch_v2_migration(&conn).expect("v2 migration should succeed");
        apply_sharing_v3_migration(&conn).expect("first v3 migration should succeed");

        let result = apply_sharing_v3_migration(&conn);

        assert!(result.is_ok());
    }

    /// Verifies that the new shares columns exist after v3 migration and default correctly.
    #[test]
    fn test_apply_sharing_v3_migration_adds_shares_columns_with_defaults() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        apply_epoch_v2_migration(&conn).expect("v2 migration should succeed");
        apply_sharing_v3_migration(&conn).expect("v3 migration should succeed");

        conn.execute_batch(
            "INSERT INTO contacts (contact_id, display_name, public_key, created_at)
             VALUES ('00000000-0000-4000-8000-000000000001', 'Test', X'0000000000000000000000000000000000000000000000000000000000000000', 1);
             INSERT INTO nodes (node_id, parent_id, node_type, name, created_at, modified_at, size_bytes, file_key_wrapped)
             VALUES ('00000000-0000-4000-8000-000000000002', NULL, 'file', 'test.txt', 1, 1, 0, X'0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000');
             INSERT INTO shares (share_id, file_id, contact_id, file_share_id, cloud_path, created_at)
             VALUES ('00000000-0000-4000-8000-000000000003',
                     '00000000-0000-4000-8000-000000000002',
                     '00000000-0000-4000-8000-000000000001',
                     'fsid-1', 'shared/fsid-1/', 1000);",
        )
        .expect("test row should insert");

        let (download_key_id, receipt_requested, receipt_received_at): (Option<String>, i64, Option<i64>) = conn
            .query_row(
                "SELECT download_key_id, receipt_requested, receipt_received_at FROM shares WHERE share_id = '00000000-0000-4000-8000-000000000003'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("row should be readable");

        assert_eq!(download_key_id, None);
        assert_eq!(receipt_requested, 0);
        assert_eq!(receipt_received_at, None);
    }

    /// Verifies that `apply_sharing_v4_migration` adds `import_receipt_received_at` and
    /// that `validate_manifest_meta` accepts schema version `'4'`.
    #[test]
    fn test_apply_sharing_v4_migration_upgrades_version_3_to_4() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        apply_epoch_v2_migration(&conn).expect("v2 migration should succeed");
        apply_sharing_v3_migration(&conn).expect("v3 migration should succeed");

        apply_sharing_v4_migration(&conn).expect("v4 migration should succeed");

        let version: String = conn
            .query_row(
                "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .expect("schema_version should be readable");
        assert_eq!(version, "4");

        // validate_manifest_meta must accept v4.
        let result = validate_manifest_meta(&conn);
        assert!(
            result.is_ok(),
            "validate_manifest_meta should accept version 4"
        );

        // The new column must exist and be NULL by default.
        let col: Option<i64> = conn
            .query_row(
                "SELECT import_receipt_received_at FROM shares LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .expect("query should succeed")
            .unwrap_or(None);
        assert_eq!(col, None);
    }

    /// Verifies that `apply_epoch_v2_migration` is idempotent when already at version 4.
    #[test]
    fn test_apply_epoch_v2_migration_is_idempotent_when_already_at_version_4() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        apply_epoch_v2_migration(&conn).expect("v2 migration should succeed");
        apply_sharing_v3_migration(&conn).expect("v3 migration should succeed");
        apply_sharing_v4_migration(&conn).expect("v4 migration should succeed");

        let result = apply_epoch_v2_migration(&conn);
        assert!(
            result.is_ok(),
            "v2 migration should be idempotent when vault is at v4"
        );
    }

    /// Verifies that `apply_sharing_v3_migration` is idempotent when already at version 4.
    #[test]
    fn test_apply_sharing_v3_migration_is_idempotent_when_already_at_version_4() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        apply_epoch_v2_migration(&conn).expect("v2 migration should succeed");
        apply_sharing_v3_migration(&conn).expect("v3 migration should succeed");
        apply_sharing_v4_migration(&conn).expect("v4 migration should succeed");

        let result = apply_sharing_v3_migration(&conn);
        assert!(
            result.is_ok(),
            "v3 migration should be idempotent when vault is at v4"
        );
    }

    /// Verifies that `apply_sharing_v4_migration` is idempotent when already at version 4.
    #[test]
    fn test_apply_sharing_v4_migration_is_idempotent_when_already_at_version_4() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        apply_canonical_schema(&conn).expect("schema should apply");
        seed_manifest_meta(&conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        apply_epoch_v2_migration(&conn).expect("v2 migration should succeed");
        apply_sharing_v3_migration(&conn).expect("v3 migration should succeed");
        apply_sharing_v4_migration(&conn).expect("first v4 migration should succeed");

        let result = apply_sharing_v4_migration(&conn);
        assert!(result.is_ok(), "second v4 migration should be idempotent");
    }

    /// Applies the full migration chain through v9 onto a freshly seeded in-memory schema.
    fn migrate_through_v9(conn: &Connection) {
        apply_canonical_schema(conn).expect("schema should apply");
        seed_manifest_meta(conn, Uuid::new_v4(), 4_194_304, false).expect("seed should succeed");
        apply_epoch_v2_migration(conn).expect("v2 migration should succeed");
        apply_sharing_v3_migration(conn).expect("v3 migration should succeed");
        apply_sharing_v4_migration(conn).expect("v4 migration should succeed");
        apply_backup_v5_migration(conn).expect("v5 migration should succeed");
        apply_pending_backup_v6_migration(conn).expect("v6 migration should succeed");
        apply_device_id_v7_migration(conn).expect("v7 migration should succeed");
        apply_gdrive_sharing_v8_migration(conn).expect("v8 migration should succeed");
        apply_shares_cascade_v9_migration(conn).expect("v9 migration should succeed");
    }

    /// Verifies that `apply_file_shares_v10_migration` migrates a version-9 schema to version 10,
    /// creates an insertable `file_shares` table, and that `validate_manifest_meta` accepts v10.
    #[test]
    fn test_apply_file_shares_v10_migration_upgrades_version_9_to_10() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        migrate_through_v9(&conn);

        apply_file_shares_v10_migration(&conn).expect("v10 migration should succeed");

        let version: String = conn
            .query_row(
                "SELECT value FROM manifest_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .expect("schema_version should be readable");
        assert_eq!(version, "10");

        let result = validate_manifest_meta(&conn);
        assert!(result.is_ok(), "validate_manifest_meta should accept v10");

        conn.execute(
            "INSERT INTO file_shares (file_share_id, share_file_id, share_file_key_wrapped, chunk_uuids, chunk_size, file_size, file_name, created_at)
             VALUES ('fsid-1', 'sfid-1', X'00', '[\"a\"]', 4194304, 1, 'test.txt', 1000)",
            [],
        )
        .expect("file_shares row should insert");
    }

    /// Verifies that `apply_file_shares_v10_migration` is idempotent when already at version 10.
    #[test]
    fn test_apply_file_shares_v10_migration_is_idempotent_when_already_at_version_10() {
        let conn = Connection::open_in_memory().expect("in-memory connection should open");
        migrate_through_v9(&conn);
        apply_file_shares_v10_migration(&conn).expect("first v10 migration should succeed");

        let result = apply_file_shares_v10_migration(&conn);
        assert!(result.is_ok(), "second v10 migration should be idempotent");
    }
}
