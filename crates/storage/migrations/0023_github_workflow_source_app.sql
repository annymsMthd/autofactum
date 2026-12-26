-- Expand-only storage for the separately governed, read-only workflow-source App.
-- Existing target-publication and merge credentials are deliberately not copied.

CREATE TABLE github_workflow_source_app_connections (
    factory_id uuid NOT NULL DEFAULT autofactum_default_factory_id()
        REFERENCES factories(id) ON DELETE RESTRICT,
    role text NOT NULL DEFAULT 'workflow-source'
        CHECK (role = 'workflow-source'),
    singleton boolean NOT NULL DEFAULT true CHECK (singleton),
    app_id bigint NOT NULL CHECK (app_id > 0),
    app_slug text NOT NULL CHECK (app_slug <> ''),
    installation_id bigint CHECK (installation_id > 0),
    repositories jsonb NOT NULL DEFAULT '[]'::jsonb
        CHECK (jsonb_typeof(repositories) = 'array'),
    pem_sha256 bytea NOT NULL CHECK (octet_length(pem_sha256) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (factory_id, singleton),
    UNIQUE (factory_id, app_id),
    UNIQUE (factory_id, pem_sha256)
);

CREATE TABLE github_workflow_source_app_setup_states (
    factory_id uuid NOT NULL DEFAULT autofactum_default_factory_id()
        REFERENCES factories(id) ON DELETE RESTRICT,
    role text NOT NULL DEFAULT 'workflow-source'
        CHECK (role = 'workflow-source'),
    state_sha256 bytea NOT NULL CHECK (octet_length(state_sha256) = 32),
    origin text NOT NULL CHECK (origin <> ''),
    expires_at timestamptz NOT NULL,
    consumed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (factory_id, role, state_sha256)
);

CREATE INDEX github_workflow_source_setup_states_expiry_idx
    ON github_workflow_source_app_setup_states (factory_id, expires_at)
    WHERE consumed_at IS NULL;

-- Serialize credential-role writes for a Factory and reject reuse of either the
-- GitHub App identity or private-key digest across source and write-capable roles.
CREATE FUNCTION enforce_github_workflow_source_role_separation()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended(NEW.factory_id::text, 107));

    IF TG_TABLE_NAME = 'github_workflow_source_app_connections' THEN
        IF EXISTS (
            SELECT 1 FROM github_app_connections
             WHERE factory_id = NEW.factory_id
               AND (app_id = NEW.app_id OR pem_sha256 = NEW.pem_sha256)
        ) OR EXISTS (
            SELECT 1 FROM github_merge_app_connections
             WHERE factory_id = NEW.factory_id
               AND (app_id = NEW.app_id OR pem_sha256 = NEW.pem_sha256)
        ) THEN
            RAISE check_violation
                USING MESSAGE = 'GitHub workflow-source credential role must be distinct';
        END IF;
    ELSIF EXISTS (
        SELECT 1 FROM github_workflow_source_app_connections
         WHERE factory_id = NEW.factory_id
           AND (app_id = NEW.app_id OR pem_sha256 = NEW.pem_sha256)
    ) THEN
        RAISE check_violation
            USING MESSAGE = 'GitHub workflow-source credential role must be distinct';
    END IF;

    RETURN NEW;
END;
$$;

CREATE TRIGGER github_workflow_source_role_separation
    BEFORE INSERT OR UPDATE OF factory_id, app_id, pem_sha256
    ON github_workflow_source_app_connections
    FOR EACH ROW EXECUTE FUNCTION enforce_github_workflow_source_role_separation();

CREATE TRIGGER github_target_workflow_source_role_separation
    BEFORE INSERT OR UPDATE OF factory_id, app_id, pem_sha256
    ON github_app_connections
    FOR EACH ROW EXECUTE FUNCTION enforce_github_workflow_source_role_separation();

CREATE TRIGGER github_merge_workflow_source_role_separation
    BEFORE INSERT OR UPDATE OF factory_id, app_id, pem_sha256
    ON github_merge_app_connections
    FOR EACH ROW EXECUTE FUNCTION enforce_github_workflow_source_role_separation();
