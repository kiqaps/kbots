-- Bootstrap metadata table for M0 migration verification; full v1 domain schema lands in M1.1 (#18).
CREATE TABLE IF NOT EXISTS _kbots_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
