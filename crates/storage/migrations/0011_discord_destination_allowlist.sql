-- Expand-only deployment configuration for exact Discord delivery scopes.
-- An empty thread_id represents the channel itself; non-empty values represent
-- an exact thread beneath that channel.

CREATE TABLE discord_connection_destinations (
    connection_id text NOT NULL REFERENCES discord_connections(id) ON DELETE CASCADE,
    guild_id text NOT NULL CHECK (guild_id ~ '^[0-9]{1,20}$'),
    channel_id text NOT NULL CHECK (channel_id ~ '^[0-9]{1,20}$'),
    thread_id text NOT NULL DEFAULT '' CHECK (
        thread_id = '' OR thread_id ~ '^[0-9]{1,20}$'
    ),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (connection_id, guild_id, channel_id, thread_id)
);

CREATE INDEX discord_connection_destinations_connection_idx
    ON discord_connection_destinations (connection_id);

CREATE INDEX provider_deliveries_run_node_idx
    ON provider_deliveries (run_id, node_id, created_at);
