-- Expand-only lifecycle state for operator-managed Discord connections.
-- This table intentionally has no foreign key to discord_connections so a
-- disconnected tombstone survives removal of credential metadata.

CREATE TABLE discord_connection_lifecycle (
    connection_id text PRIMARY KEY CHECK (
        connection_id ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'
    ),
    status text NOT NULL CHECK (
        status IN ('ready', 'invalid', 'rotating', 'disconnected')
    ),
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO discord_connection_lifecycle (connection_id, status)
SELECT id, 'ready' FROM discord_connections
ON CONFLICT (connection_id) DO NOTHING;
