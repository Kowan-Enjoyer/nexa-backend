-- Short links. `code` is the 7-character public identifier; the primary key
-- doubles as the uniqueness check when generating codes.
CREATE TABLE links (
    code        TEXT        PRIMARY KEY,
    target_url  TEXT        NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Set to take a link down (it then answers 410 Gone).
    disabled_at TIMESTAMPTZ
);
