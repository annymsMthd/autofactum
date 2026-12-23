CREATE TABLE production_lines (
    id uuid PRIMARY KEY,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE production_line_drafts (
    line_id uuid PRIMARY KEY REFERENCES production_lines(id) ON DELETE RESTRICT,
    revision bigint NOT NULL CHECK (revision > 0),
    definition jsonb NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE production_line_versions (
    line_id uuid NOT NULL REFERENCES production_lines(id) ON DELETE RESTRICT,
    version bigint NOT NULL CHECK (version > 0),
    draft_revision bigint NOT NULL CHECK (draft_revision > 0),
    definition jsonb NOT NULL,
    content_sha256 bytea NOT NULL CHECK (octet_length(content_sha256) = 32),
    published_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (line_id, version),
    UNIQUE (line_id, draft_revision)
);

CREATE INDEX production_lines_created_at_id_idx
    ON production_lines (created_at, id);
CREATE INDEX production_line_versions_line_published_idx
    ON production_line_versions (line_id, published_at, version);

CREATE FUNCTION reject_production_line_version_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'published production line versions are immutable'
        USING ERRCODE = '55000';
END;
$$;

CREATE TRIGGER production_line_versions_immutable
BEFORE UPDATE OR DELETE ON production_line_versions
FOR EACH ROW EXECUTE FUNCTION reject_production_line_version_mutation();
