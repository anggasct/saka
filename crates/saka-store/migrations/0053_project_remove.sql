CREATE TABLE project_v53 (
  id                TEXT    PRIMARY KEY,
  name              TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
  workspace_repo_id TEXT    NOT NULL REFERENCES repo(id),
  project_path      TEXT    NOT NULL,
  base_branch       TEXT    NOT NULL,
  config_commit     TEXT    NOT NULL CHECK (length(config_commit) = 40),
  config_sha256     TEXT    NOT NULL DEFAULT 'sha256:0000000000000000000000000000000000000000000000000000000000000000'
                    CHECK (length(config_sha256) = 71),
  config_error      TEXT    CHECK (config_error IS NULL OR json_valid(config_error)),
  hook_skip         TEXT    NOT NULL DEFAULT '[]'
                    CHECK (json_valid(hook_skip) AND json_type(hook_skip) = 'array'),
  workflow          TEXT    NOT NULL DEFAULT '{"preset":"full_loop","spec":true,"change_request":null,"stages":[{"stage":"dev","trigger":"auto"},{"stage":"review","trigger":"auto"},{"stage":"fix","trigger":"auto"},{"stage":"merge","trigger":"manual"}]}'
                    CHECK (json_valid(workflow)),
  verify            TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(verify)),
  removed_at        INTEGER,
  removed_reason    TEXT    CHECK (removed_reason IS NULL OR length(removed_reason) BETWEEN 1 AND 500),
  removed_by        TEXT,
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL,
  CHECK ((removed_at IS NULL) = (removed_reason IS NULL) AND (removed_at IS NULL) = (removed_by IS NULL)),
  UNIQUE (workspace_repo_id, project_path)
) STRICT;

INSERT INTO project_v53 (
  id, name, workspace_repo_id, project_path, base_branch, config_commit, config_sha256,
  config_error, hook_skip, workflow, verify, created_at, updated_at
)
SELECT
  id, name, workspace_repo_id, project_path, base_branch, config_commit, config_sha256,
  config_error, hook_skip, workflow, verify, created_at, updated_at
FROM project;

DROP TABLE project;
ALTER TABLE project_v53 RENAME TO project;
CREATE INDEX project_workspace_repo_idx ON project (workspace_repo_id);
CREATE INDEX project_active_idx ON project (created_at, id) WHERE removed_at IS NULL;
