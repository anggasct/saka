CREATE TABLE tracker_intake (
  id             TEXT    PRIMARY KEY,
  project_id     TEXT    NOT NULL REFERENCES project(id),
  integration_id TEXT    NOT NULL CHECK (length(integration_id) BETWEEN 1 AND 64),
  provider       TEXT    NOT NULL CHECK (length(provider) BETWEEN 1 AND 64),
  container_id   TEXT    NOT NULL CHECK (length(container_id) BETWEEN 1 AND 255),
  external_id    TEXT    NOT NULL CHECK (length(external_id) BETWEEN 1 AND 255),
  display_key    TEXT    NOT NULL CHECK (length(display_key) BETWEEN 1 AND 128),
  repo_id        TEXT    REFERENCES repo(id),
  url            TEXT    NOT NULL CHECK (length(url) BETWEEN 1 AND 2048),
  title          TEXT    NOT NULL CHECK (length(title) BETWEEN 1 AND 120),
  author         TEXT    NOT NULL CHECK (length(author) BETWEEN 1 AND 255),
  state          TEXT    NOT NULL CHECK (state IN (
                   'accepted','drafting','awaiting_decision','awaiting_approval',
                   'approved','in_progress','in_review','done','dismissed','closed','failed'
                 )),
  lane           TEXT    NOT NULL CHECK (lane IN ('bugfix','draft')),
  kind           TEXT    NOT NULL CHECK (kind IN ('feature','bugfix','refactor','chore','security_patch')),
  cause          TEXT    NOT NULL CHECK (cause IN ('state','label','comment','author','operator')),
  actor          TEXT    NOT NULL,
  spec_id        TEXT    REFERENCES spec(id),
  draft_id       TEXT    REFERENCES spec_draft(id),
  synced_state   TEXT,
  failure        TEXT    CHECK (failure IS NULL OR json_valid(failure)),
  retries        INTEGER NOT NULL DEFAULT 0 CHECK (retries BETWEEN 0 AND 3),
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL,
  CHECK ((state = 'failed') = (failure IS NOT NULL))
) STRICT;

INSERT INTO tracker_intake (
  id, project_id, integration_id, provider, container_id, external_id, display_key,
  repo_id, url, title, author, state, lane, kind, cause, actor,
  spec_id, draft_id, synced_state, failure, retries, created_at, updated_at
)
SELECT
  i.id,
  i.project_id,
  r.integration_id,
  r.provider,
  r.full_name,
  CAST(i.number AS TEXT),
  '#' || CAST(i.number AS TEXT),
  i.repo_id,
  i.url,
  i.title,
  i.author,
  i.state,
  i.lane,
  i.kind,
  i.cause,
  i.actor,
  i.spec_id,
  i.draft_id,
  NULL,
  i.failure,
  i.retries,
  i.created_at,
  i.updated_at
FROM issue_intake i
JOIN repo r ON r.id = i.repo_id;

DROP TABLE issue_intake;

CREATE UNIQUE INDEX tracker_intake_one_live
  ON tracker_intake (integration_id, container_id, external_id)
  WHERE state NOT IN ('dismissed','closed','done');
CREATE INDEX tracker_intake_project_state ON tracker_intake (project_id, state);
CREATE INDEX tracker_intake_spec ON tracker_intake (spec_id) WHERE spec_id IS NOT NULL;
CREATE INDEX tracker_intake_draft ON tracker_intake (draft_id) WHERE draft_id IS NOT NULL;
CREATE INDEX tracker_intake_repo ON tracker_intake (repo_id) WHERE repo_id IS NOT NULL;

CREATE TABLE tracker_signal_cursor (
  integration_id TEXT    NOT NULL CHECK (length(integration_id) BETWEEN 1 AND 64),
  container_id   TEXT    NOT NULL CHECK (length(container_id) BETWEEN 1 AND 255),
  external_id    TEXT    NOT NULL CHECK (length(external_id) BETWEEN 1 AND 255),
  updated_at     INTEGER NOT NULL,
  through        INTEGER NOT NULL,
  seen_ids       TEXT    NOT NULL CHECK (json_valid(seen_ids)),
  PRIMARY KEY (integration_id, container_id, external_id)
) STRICT;

INSERT INTO tracker_signal_cursor (
  integration_id, container_id, external_id, updated_at, through, seen_ids
)
SELECT
  r.integration_id,
  r.full_name,
  CAST(c.number AS TEXT),
  c.updated_at,
  c.through,
  c.seen_ids
FROM issue_signal_cursor c
JOIN repo r ON r.id = c.repo_id;

DROP TABLE issue_signal_cursor;

CREATE TABLE tracker_scan_cursor (
  project_id     TEXT    NOT NULL REFERENCES project(id),
  integration_id TEXT    NOT NULL CHECK (length(integration_id) BETWEEN 1 AND 64),
  container_id   TEXT    NOT NULL CHECK (length(container_id) BETWEEN 1 AND 255),
  through        INTEGER NOT NULL,
  PRIMARY KEY (project_id, integration_id, container_id)
) STRICT;

INSERT INTO tracker_scan_cursor (
  project_id, integration_id, container_id, through
)
SELECT
  c.project_id,
  r.integration_id,
  r.full_name,
  c.through
FROM issue_scan_cursor c
JOIN repo r ON r.id = c.repo_id;

DROP TABLE issue_scan_cursor;

CREATE TABLE tracker_decision_mirror (
  decision_id       TEXT    PRIMARY KEY REFERENCES decision_request(id),
  intake_id         TEXT    NOT NULL REFERENCES tracker_intake(id),
  token             TEXT    NOT NULL UNIQUE CHECK (length(token) BETWEEN 1 AND 32),
  posted_comment_id TEXT,
  reply_signal_id   TEXT,
  reply_actor       TEXT,
  posted_at         INTEGER,
  answered_at       INTEGER,
  CHECK (posted_comment_id IS NULL OR posted_at IS NOT NULL),
  CHECK (reply_signal_id IS NULL OR answered_at IS NOT NULL)
) STRICT;

CREATE INDEX tracker_decision_mirror_open
  ON tracker_decision_mirror (intake_id)
  WHERE answered_at IS NULL;
