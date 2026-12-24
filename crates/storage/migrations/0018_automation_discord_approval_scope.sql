ALTER TABLE automation_settings
    ADD COLUMN approval_connection_id text,
    ADD COLUMN approval_guild_id text,
    ADD COLUMN approval_channel_id text,
    ADD COLUMN approval_thread_id text,
    ADD CONSTRAINT automation_settings_approval_scope_check CHECK (
        (
            approval_connection_id IS NULL
            AND approval_guild_id IS NULL
            AND approval_channel_id IS NULL
            AND approval_thread_id IS NULL
        ) OR (
            approval_connection_id ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'
            AND approval_guild_id ~ '^[0-9]{1,20}$'
            AND approval_channel_id ~ '^[0-9]{1,20}$'
            AND (approval_thread_id IS NULL OR approval_thread_id ~ '^[0-9]{1,20}$')
        )
    );
