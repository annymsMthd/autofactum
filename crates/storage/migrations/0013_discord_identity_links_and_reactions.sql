-- Expand-only trusted Discord identity and exact-message reaction state.
-- Existing rows are deliberately not trusted until they are provider-reverified.

ALTER TABLE provider_identity_links
    ADD COLUMN connection_id text,
    ADD COLUMN guild_id text CHECK (guild_id IS NULL OR guild_id ~ '^[0-9]{1,20}$'),
    ADD COLUMN lifecycle_state text NOT NULL DEFAULT 'verification_required'
        CHECK (lifecycle_state IN ('verification_required', 'active', 'revoked')),
    ADD COLUMN verification_provenance text,
    ADD COLUMN verified_at timestamptz,
    ADD COLUMN revoked_at timestamptz,
    ADD COLUMN updated_at timestamptz NOT NULL DEFAULT now(),
    ADD CONSTRAINT provider_identity_links_verified_state CHECK (
        lifecycle_state <> 'active'
        OR (connection_id IS NOT NULL AND guild_id IS NOT NULL
            AND verification_provenance IS NOT NULL AND verified_at IS NOT NULL)
    ),
    ADD CONSTRAINT provider_identity_links_revoked_state CHECK (
        lifecycle_state <> 'revoked' OR revoked_at IS NOT NULL
    );

CREATE TABLE provider_identity_verifications (
    id uuid PRIMARY KEY,
    provider text NOT NULL CHECK (provider = 'discord'),
    provider_subject text NOT NULL CHECK (provider_subject ~ '^[0-9]{1,20}$'),
    human_identity_id uuid NOT NULL REFERENCES human_identities(id),
    connection_id text NOT NULL CHECK (connection_id <> ''),
    guild_id text NOT NULL CHECK (guild_id ~ '^[0-9]{1,20}$'),
    provenance text NOT NULL CHECK (provenance <> ''),
    account_kind text NOT NULL CHECK (account_kind IN ('human', 'bot', 'system', 'automation')),
    outcome text NOT NULL CHECK (outcome IN ('verified', 'rejected')),
    verified_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX provider_identity_verifications_subject_idx
    ON provider_identity_verifications (provider, provider_subject, verified_at DESC);

CREATE TABLE discord_reaction_watches (
    id uuid PRIMARY KEY,
    connection_id text NOT NULL CHECK (connection_id <> ''),
    guild_id text NOT NULL CHECK (guild_id ~ '^[0-9]{1,20}$'),
    channel_id text NOT NULL CHECK (channel_id ~ '^[0-9]{1,20}$'),
    thread_id text NOT NULL DEFAULT '' CHECK (
        thread_id = '' OR thread_id ~ '^[0-9]{1,20}$'
    ),
    provider_message_id text NOT NULL CHECK (provider_message_id ~ '^[0-9]{1,20}$'),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'stopped')),
    last_outcome text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (connection_id, provider_message_id),
    UNIQUE (connection_id, guild_id, channel_id, thread_id, provider_message_id)
);

ALTER TABLE provider_interactions
    ADD COLUMN emoji text,
    ADD COLUMN human_identity_id uuid REFERENCES human_identities(id),
    ADD COLUMN trusted boolean NOT NULL DEFAULT false;

CREATE UNIQUE INDEX provider_interactions_discord_reaction_once
    ON provider_interactions
       (connection_id, provider_message_id, emoji, provider_subject)
    WHERE provider = 'discord' AND provider_message_id IS NOT NULL AND emoji IS NOT NULL;

CREATE INDEX provider_interactions_recent_discord_idx
    ON provider_interactions (received_at DESC)
    WHERE provider = 'discord';
